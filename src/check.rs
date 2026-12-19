//! Problems in a merged devicetree: the binding and reference checks Zephyr's edtlib makes, and
//! dtc's messages, each mapped to the source line to fix through the origin comments.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::binding::{self, Binding, PropSpec, Yaml};
use crate::build;
use crate::source::{Cell, Doc, Node, Origin, Piece, Property};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    /// A write that has no effect, or a reference the build shows the driver does not use.
    Note,
}

/// Which check found a problem, serialized as the group the problem lists show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    Binding,
    Reference,
    Dtc,
    /// A message of dtschema's `dt-validate` ([`crate::schema`]).
    Schema,
    /// Two enabled nodes claim one pin, register range, interrupt or DMA channel.
    Conflict,
    /// A write or an overlay the build does not apply ([`crate::effect::overrides`]).
    Override,
    /// A device that cannot be ready at boot ([`crate::effect::not_ready`]).
    Boot,
    /// An error of the build log.
    Build,
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::Binding => "binding",
            Self::Reference => "reference",
            Self::Dtc => "dtc",
            Self::Schema => "schema",
            Self::Conflict => "conflict",
            Self::Override => "override",
            Self::Boot => "boot",
            Self::Build => "build",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub kind: Check,
    /// Full path of the node.
    pub node: String,
    pub property: Option<String>,
    /// One short line.
    pub message: String,
    /// The rule and what breaks, in one or two sentences.
    pub why: String,
    /// What to add or change, and in which file.
    pub fix: String,
    /// The source line to fix, from the origin comments; `None` when the text has none.
    pub at: Option<Origin>,
    /// 0-based row in the checked text (the merged `zephyr.dts`).
    pub row: usize,
    /// The fix as an exact change, when there is one.
    pub edit: Option<Edit>,
    /// For a device not ready at boot: its name, the name of each dependency its driver takes as
    /// a device down to the one that is not ready, then what that one is (`is disabled`). Empty
    /// for other problems.
    pub chain: Vec<String>,
}

/// A fix that can be written for the user, in an override block of the application's overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// The problem node's property `from` renamed `to`, its value kept.
    Rename { from: String, to: String },
    /// `status = "okay"` on the node at this path.
    Enable(String),
}

/// Binding and reference checks on a merged devicetree, in row order, with every binding of a
/// compatible (one per `on-bus:`) from `bindings`; `overlay` is the file fixes that enable a node
/// go to, as the user should read it.
pub fn check(doc: &Doc, bindings: &binding::Index, overlay: &Path) -> Vec<Problem> {
    let found = bindings.found(doc);
    let mut ctx = Ctx {
        found: &found,
        doc,
        overlay: &crate::slashed(overlay),
        out: Vec::new(),
    };
    for top in doc.nodes.iter().filter(|n| n.path == "/") {
        ctx.node(top, &mut Vec::new(), None, &[]);
    }
    let mut out = std::mem::take(&mut ctx.out);
    out.sort_by_key(|p| (p.row, p.severity));
    out
}

/// Runs `dtc` on `text` (the merged tree that `doc` was parsed from), or on the file `blob` it
/// was read from, with the warning `flags`; `zephyr` when the tree is a Zephyr build's.
pub fn dtc(
    doc: &Doc,
    text: &str,
    blob: Option<&Path>,
    dtc: &Path,
    flags: &[String],
    zephyr: bool,
) -> anyhow::Result<Vec<Problem>> {
    let stderr = build::dtc_check(text, blob, dtc, flags)?;
    let mut found = dtc_problems(doc, &stderr, zephyr);
    // The nodes `dtc -@` adds after its checks, which read as faulty when checked again.
    let added = ["__symbols__", "__fixups__", "__local_fixups__"];
    found.retain(|p| !added.contains(&p.node.split('/').nth(1).unwrap_or_default()));
    Ok(found)
}

/// dtc's stderr as problems, its lines of the merged text mapped back to the source through `doc`.
/// A line with no source is in `zephyr.dts` for a Zephyr tree; another tree has no source to name.
pub fn dtc_problems(doc: &Doc, stderr: &str, zephyr: bool) -> Vec<Problem> {
    static LOC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[A-Za-z ]+: )?\S+:(\d+)\.\d+(?:-\d+(?:\.\d+)?)?:? (.*)$").unwrap()
    });
    static CHECK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(Warning|ERROR) \(([\w-]+)\): (.*)$").unwrap());
    let mut out = Vec::new();
    for line in stderr.lines().map(str::trim) {
        // dtc 1.8 also notes, on the output file, each check it skipped because one it builds on
        // failed; the dtc of Zephyr's SDK does not, and the line names no node.
        let skip = ["ERROR: Input tree", "FATAL"]
            .iter()
            .any(|s| line.starts_with(s))
            || line.contains("Failed prerequisite");
        if line.is_empty() || skip {
            continue;
        }
        let (row, rest) = match LOC.captures(line) {
            Some(c) => (
                c[1].parse::<usize>().ok().map(|l| l.saturating_sub(1)),
                c.get(2),
            ),
            None => (None, None),
        };
        // A message with no source position, as on a blob, names dtc's output instead.
        let rest = rest.map_or(line, |m| m.as_str());
        let rest = rest.strip_prefix("<stdout>: ").unwrap_or(rest);
        let (severity, name, node, property, message) = match CHECK.captures(rest) {
            Some(c) => {
                let body = c.get(3).map_or("", |m| m.as_str());
                let (path, message) = body.split_once(": ").unwrap_or(("", body));
                let (node, prop) = match path.split_once(':') {
                    Some((n, p)) => (n, Some(p.to_string())),
                    None => (path, None),
                };
                let severity = if &c[1] == "ERROR" {
                    Severity::Error
                } else {
                    Severity::Warning
                };
                (severity, c[2].to_string(), node.to_string(), prop, message)
            }
            None => (Severity::Error, "syntax".into(), String::new(), None, rest),
        };
        let row = row.or_else(|| Some(doc.find_path(&node)?.row)).unwrap_or(0);
        let node = match node.as_str() {
            "" => doc.node_at(row).map_or("/".into(), |n| n.path.clone()),
            _ => node,
        };
        let at = doc.origin_at(row).cloned();
        let place = match &at {
            Some(o) => format!("{}:{}", crate::slashed(&o.file), o.line),
            None if zephyr => format!("zephyr.dts:{}", row + 1),
            None => "the source of the tree".into(),
        };
        let (why, fix) = dtc_text(&name, &node, &place, zephyr);
        out.push(Problem {
            severity,
            kind: Check::Dtc,
            node,
            property,
            message: format!("{name}: {message}"),
            why,
            fix,
            at,
            row,
            edit: None,
            chain: Vec::new(),
        });
    }
    out
}

/// Why and fix for a dtc check by name; the common ones in words, the rest generic, as are the
/// ones that speak of Zephyr on another tree.
fn dtc_text(name: &str, node: &str, place: &str, zephyr: bool) -> (String, String) {
    let (why, fix) = match name {
        "unit_address_vs_reg" => (
            "A node name with @address needs reg or ranges, and a node with reg needs the @address; \
             Zephyr runs dtc with -E unit_address_vs_reg, so this fails the build.",
            "add reg to {node} or drop the @address from its name, in {place}",
        ),
        "simple_bus_reg" => (
            "A child of a simple-bus needs a reg whose first address equals the @address in its name.",
            "make the @address of {node} match its first reg address, in {place}",
        ),
        "avoid_unnecessary_addr_size" => (
            "#address-cells and #size-cells only matter when a child has reg or ranges; no child of \
             this node has.",
            "remove #address-cells and #size-cells from {node}, in {place}",
        ),
        "avoid_default_addr_size" => (
            "The parent sets no #address-cells or #size-cells, so dtc assumes 2 and 1 for this reg.",
            "set #address-cells and #size-cells in the parent of {node}, in {place}",
        ),
        "unique_unit_address_if_enabled" => (
            "Two enabled nodes under one parent have the same unit address; Zephyr turns this dtc \
             warning on so overlapping devices show up.",
            "disable one of the two nodes or fix the @address of {node}, in {place}",
        ),
        "unit_address_format" => (
            "A unit address is lowercase hex without 0x and without leading zeros.",
            "rename {node} with a plain lowercase hex address, in {place}",
        ),
        "reg_format" => (
            "reg must hold whole entries of the parent's #address-cells plus #size-cells.",
            "fix the cell count of reg on {node}, in {place}",
        ),
        "interrupts_property" => (
            "interrupts must hold whole entries of the interrupt parent's #interrupt-cells.",
            "give each interrupt of {node} exactly #interrupt-cells cells, in {place}",
        ),
        "phandle_references" => (
            "A &label or &{/path} names no node in the tree.",
            "fix the spelling of the reference or define the label, in {place}",
        ),
        "syntax" => (
            "dtc could not read the merged devicetree here, so it checked nothing after it.",
            "fix the syntax at {place}",
        ),
        n if n.ends_with("_property") => (
            "The value does not split into whole entries of the provider's #...-cells.",
            "give each entry on {node} exactly the provider's #...-cells cells, in {place}",
        ),
        _ => (
            "dtc's {name} check reports this. Zephyr runs dtc on zephyr.dts and fails the build on \
             its errors.",
            "change {node} as the message says, in {place}",
        ),
    };
    let why = match why.contains("Zephyr") && !zephyr {
        true => "dtc's {name} check reports this.",
        false => why,
    };
    let fill = |s: &str| {
        s.replace("{node}", node)
            .replace("{place}", place)
            .replace("{name}", name)
    };
    (fill(why), fill(fix))
}

struct Ctx<'a> {
    found: &'a HashMap<String, Vec<Binding>>,
    doc: &'a Doc,
    overlay: &'a str,
    out: Vec<Problem>,
}

/// The type dtlib gives a value (`Property.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DtType {
    Empty,
    Num,
    Nums,
    Bytes,
    Str,
    Strs,
    Path,
    Phandle,
    Phandles,
    PhandlesAndNums,
    Compound,
}

/// A number or string out of a value, for `enum`, `const`, `min` and `max`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Val<'a> {
    Int(i64),
    Str(&'a str),
}

impl Val<'_> {
    fn is(&self, y: &Yaml) -> bool {
        match (self, y) {
            (Val::Int(a), Yaml::Int(b)) => a == b,
            (Val::Str(a), Yaml::Str(b)) => a == b,
            _ => false,
        }
    }

    fn show(&self) -> String {
        match self {
            Val::Int(n) => n.to_string(),
            Val::Str(s) => format!("\"{s}\""),
        }
    }
}

impl<'a> Ctx<'a> {
    /// Every binding of `compatible`.
    fn all(&self, compatible: &str) -> &'a [Binding] {
        self.found.get(compatible).map_or(&[], Vec::as_slice)
    }

    /// The node's binding as [`binding::shown`] gives it.
    fn node_binding(&self, n: &Node) -> Option<Binding> {
        binding::shown(n, self.doc, &|c| self.all(c))
    }

    fn node(
        &mut self,
        node: &'a Node,
        parents: &mut Vec<&'a Node>,
        parent_binding: Option<&'a Binding>,
        on_buses: &[&'a str],
    ) {
        let okay = node.okay();
        let binding = self.binding(node, parent_binding, on_buses, okay);
        if let Some(b) = binding {
            self.props(node, b, okay, parents);
        }
        // A node under a disabled node is off too, whatever its own status says.
        self.refs(node, okay && parents.iter().all(|p| p.okay()));
        parents.push(node);
        for c in &node.children {
            let buses = binding::child_buses(binding, on_buses, c);
            self.node(c, parents, binding, &buses);
        }
        parents.pop();
    }

    /// The node's binding as [`binding::choose`] picks it, with a problem when an okay node has
    /// none.
    fn binding(
        &mut self,
        node: &'a Node,
        parent_binding: Option<&'a Binding>,
        on_buses: &[&str],
        okay: bool,
    ) -> Option<&'a Binding> {
        let other_bus = match binding::choose(node, parent_binding, on_buses, &|c| self.all(c)) {
            Ok(b) => return b,
            Err(other_bus) => other_bus,
        };
        // The root and simple-bus containers have no binding in Zephyr.
        let container = node.path == "/" || node.compatibles().any(|c| c == "simple-bus");
        if okay && !container {
            let compats: Vec<String> = node.compatibles().map(|c| format!("\"{c}\"")).collect();
            let message = match other_bus.as_slice() {
                [] => format!("no binding for {}", compats.join(", ")),
                b => format!(
                    "binding for {} is for bus {}, node is on {}",
                    compats.join(", "),
                    b.join(", "),
                    on_buses.first().unwrap_or(&"none")
                ),
            };
            self.out.push(Problem {
                severity: Severity::Warning,
                kind: Check::Binding,
                node: node.path.clone(),
                property: Some("compatible".into()),
                message,
                why: "No binding matches the compatible, so edtlib checks nothing on this node \
                      and generates macros only for its standard properties (reg, interrupts, \
                      status, ...); code that reads any other property of it does not build."
                    .into(),
                fix: format!(
                    "check the spelling of the compatible in {}, or add a binding YAML for it to \
                     dts/bindings in the application or a module",
                    place(node.prop("compatible").and_then(|p| p.origin.as_ref()))
                ),
                at: node.prop("compatible").and_then(|p| p.origin.clone()),
                row: node.prop("compatible").map_or(node.row, |p| p.row),
                edit: None,
                chain: Vec::new(),
            });
        }
        None
    }

    /// Required, type, `enum`, `const`, `min`/`max` and undeclared properties (edtlib's
    /// `_init_prop`, `_prop_val` and `_check_undeclared_props`), and phandle-array cells.
    fn props(&mut self, node: &'a Node, b: &'a Binding, okay: bool, parents: &[&'a Node]) {
        let file = file_name(b);
        // edtlib reads CPU properties from /cpus when a /cpus/cpu* node lacks them.
        let cpus = parents
            .last()
            .filter(|p| p.path == "/cpus" && node.path.starts_with("/cpus/cpu"));
        for (name, spec) in &b.properties {
            let prop = node.prop(name).or_else(|| cpus?.prop(name));
            match prop {
                None if spec.required && okay => self.missing(node, name, spec, &file),
                None => {}
                Some(p) => self.value(node, p, spec, &file),
            }
        }
        if !b.properties.is_empty() {
            for p in &node.props {
                if !implicit(&p.name) && !b.properties.contains_key(&p.name) {
                    let to = close(&p.name, b.properties.keys());
                    let meant = to.map_or(String::new(), |t| format!(": did you mean {t}?"));
                    let fix = match to {
                        Some(t) => format!("rename {} to {t}", p.name),
                        None => format!("remove {}, or fix its spelling against {file}", p.name),
                    };
                    self.prop_problem(
                        Severity::Error,
                        Check::Binding,
                        node,
                        p,
                        format!("{} not declared in {file}{meant}", p.name),
                        format!(
                            "edtlib accepts only properties the binding or its includes declare \
                             (plus compatible, status, #...-cells, ...-controller and a few \
                             more) and stops the build on {}.",
                            p.name
                        ),
                        format!("{fix} in {}", place(p.origin.as_ref())),
                    );
                    self.last_edit(to.map(|t| Edit::Rename {
                        from: p.name.clone(),
                        to: t.clone(),
                    }));
                }
            }
        }
        let states = node
            .props
            .iter()
            .filter(|p| {
                p.name
                    .strip_prefix("pinctrl-")
                    .is_some_and(|i| i.parse::<u32>().is_ok())
            })
            .count();
        self.names(node, "pinctrl", states);
        let regs = node.prop("reg").map_or(Some(0), |r| {
            binding::regs(r, parents.last().copied()).map(|v| v.len())
        });
        if let Some(n) = regs {
            self.names(node, "reg", n);
        }
        // edtlib's `_interrupt_parent`: the node's own interrupt-parent, else the nearest node
        // above that is an interrupt controller or nexus, or has an interrupt-parent.
        let controller = |n: &Node| {
            n.prop("interrupt-controller").is_some() || n.prop("interrupt-map").is_some()
        };
        let iparent = std::iter::once(node)
            .chain(parents.iter().rev().copied())
            .enumerate()
            .find_map(|(i, n)| match n.prop("interrupt-parent") {
                _ if i > 0 && controller(n) => Some(Some(n)),
                Some(p) => Some(p.refs().first().and_then(|r| self.resolve(r))),
                None => None,
            })
            .flatten();
        let interrupts = match (node.prop("interrupts-extended"), node.prop("interrupts")) {
            (Some(p), _) => Some(p.refs().len()),
            (None, Some(p)) => iparent
                .and_then(|c| binding::num(c, "#interrupt-cells"))
                .filter(|&c| c > 0)
                .map(|c| binding::cells(p).count() / c as usize),
            (None, None) => Some(0),
        };
        if let Some(n) = interrupts {
            self.names(node, "interrupt", n);
        }
    }

    fn missing(&mut self, node: &'a Node, name: &str, spec: &PropSpec, file: &str) {
        // The fix goes where the node was enabled, else where it is defined.
        let (at, row) = match node.prop("status") {
            Some(s) => (s.origin.clone(), s.row),
            None => (node.origin.clone(), node.row),
        };
        let kind = spec.kind.as_deref().unwrap_or("");
        let line = match kind {
            "boolean" => format!("{name};"),
            k => format!("{name} = {};", hint(k)),
        };
        self.out.push(Problem {
            severity: Severity::Error,
            kind: Check::Binding,
            node: node.path.clone(),
            property: Some(name.into()),
            message: format!("{} missing required {name} ({file})", who(node)),
            why: format!(
                "{file} marks {name} `required: true` and the node is okay, so edtlib stops the \
                 build with \"'{name}' is marked as required in 'properties:'\"."
            ),
            fix: format!(
                "add `{line}` to the {} block in {}",
                node.reference(),
                place(at.as_ref())
            ),
            at,
            row,
            edit: None,
            chain: Vec::new(),
        });
    }

    fn value(&mut self, node: &'a Node, p: &'a Property, spec: &PropSpec, file: &str) {
        if spec.deprecated {
            self.prop_problem(
                Severity::Warning,
                Check::Binding,
                node,
                p,
                format!("{} is deprecated", p.name),
                format!(
                    "{file} marks {} `deprecated: true`; edtlib warns about it, and stops the \
                     build when its warnings are errors.",
                    p.name
                ),
                format!(
                    "remove {}, or use what {file} names instead, in {}",
                    p.name,
                    place(p.origin.as_ref())
                ),
            );
        }
        let Some(kind) = spec.kind.as_deref() else {
            return;
        };
        // `< >` is NUMS with no cells, which to_nodes() accepts.
        let empty = dt_type(p) == DtType::Nums && binding::cells(p).next().is_none();
        if !accepts(kind, dt_type(p)) && !(kind == "phandles" && empty) {
            let line = match kind {
                "boolean" => format!("{};", p.name),
                k => format!("{} = {};", p.name, hint(k)),
            };
            self.prop_problem(
                Severity::Error,
                Check::Binding,
                node,
                p,
                format!("{} should be {kind}", p.name),
                format!(
                    "{file} declares {} as `type: {kind}`; edtlib stops the build when the value \
                     is written another way.",
                    p.name
                ),
                format!("write it as `{line}` in {}", place(p.origin.as_ref())),
            );
            return;
        }
        if let Some(want) = &spec.target_compatibles
            && let Some(t) = p
                .refs()
                .into_iter()
                .filter_map(|r| self.resolve(r))
                .find(|t| !t.compatibles().any(|c| want.iter().any(|w| w == c)))
        {
            let list = want.iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>();
            let list = list.join(", ");
            self.prop_problem(
                Severity::Error,
                Check::Reference,
                node,
                p,
                format!("{} points to {}, not {list}", p.name, who(t)),
                format!(
                    "{file} lets {} point only at a node with compatible {list} \
                     (`target-compatibles:`); edtlib stops the build on any other.",
                    p.name
                ),
                format!(
                    "point {} at a {list} node, in {}",
                    p.name,
                    place(p.origin.as_ref())
                ),
            );
        }
        let len = match kind {
            "phandle-array" => self.phandle_array(node, p, spec),
            "array" | "phandles" => Some(binding::cells(p).count()),
            "string-array" => Some(p.strs().count()),
            "uint8-array" => p.value.first().map(|v| match v {
                Piece::Bytes(b) => b.len(),
                Piece::Cells { cells, .. } => cells.len(),
                _ => 0,
            }),
            _ => None,
        };
        let short = len.zip(spec.min_len).filter(|(n, min)| n < min);
        let long = len.zip(spec.max_len).filter(|(n, max)| n > max);
        if let Some((n, bound, word, most)) = short
            .map(|(n, b)| (n, b, "min-len", "at least"))
            .or(long.map(|(n, b)| (n, b, "max-len", "at most")))
        {
            self.prop_problem(
                Severity::Error,
                Check::Binding,
                node,
                p,
                format!("{} has {n} entries, {word} is {bound}", p.name),
                format!(
                    "{file} sets `{word}: {bound}` for {}; edtlib stops the build when the \
                     value has another length.",
                    p.name
                ),
                format!(
                    "give {} {most} {bound} entries, in {}",
                    p.name,
                    place(p.origin.as_ref())
                ),
            );
        }
        if kind == "phandle-array" {
            return;
        }
        let Some(vals) = values(p, kind) else { return };
        if let Some(choices) = &spec.choices
            && let Some(bad) = vals.iter().find(|v| !choices.iter().any(|c| v.is(c)))
        {
            let list = show_list(choices);
            self.prop_problem(
                Severity::Error,
                Check::Binding,
                node,
                p,
                format!("{} {} not in enum", p.name, bad.show()),
                format!(
                    "{file} allows only {list} for {}; edtlib stops the build on any other value.",
                    p.name
                ),
                format!(
                    "set {} to one of {list} in {}",
                    p.name,
                    place(p.origin.as_ref())
                ),
            );
        }
        let ints = vals.iter().filter_map(|v| match v {
            Val::Int(n) => Some(*n),
            Val::Str(_) => None,
        });
        for n in ints {
            let (bound, word) = match (spec.min, spec.max) {
                (Some(min), _) if n < min => (min, "below min"),
                (_, Some(max)) if n > max => (max, "above max"),
                _ => continue,
            };
            self.prop_problem(
                Severity::Error,
                Check::Binding,
                node,
                p,
                format!("{} {n} {word} {bound}", p.name),
                format!(
                    "{file} limits {} to {}..{}; edtlib stops the build outside it.",
                    p.name,
                    spec.min.map_or(String::new(), |m| m.to_string()),
                    spec.max.map_or(String::new(), |m| m.to_string())
                ),
                format!(
                    "set {} within the limits in {}",
                    p.name,
                    place(p.origin.as_ref())
                ),
            );
            break;
        }
        if let Some(c) = &spec.constant {
            let same = match (c, kind) {
                (Yaml::List(l), "array" | "string-array") => {
                    l.len() == vals.len() && vals.iter().zip(l).all(|(v, c)| v.is(c))
                }
                (c, "int" | "string") => vals.len() == 1 && vals[0].is(c),
                _ => true,
            };
            if !same {
                self.prop_problem(
                    Severity::Error,
                    Check::Binding,
                    node,
                    p,
                    format!("{} must be {c}", p.name),
                    format!(
                        "{file} fixes {} to {c} (`const:`); edtlib stops the build on any other \
                         value.",
                        p.name
                    ),
                    format!(
                        "set {} to {c} or remove it, in {}",
                        p.name,
                        place(p.origin.as_ref())
                    ),
                );
            }
        }
    }

    /// Each entry is a phandle followed by the target's `#<space>-cells` cells (edtlib's
    /// `_phandle_val_list`); a 0 where a phandle goes is an empty entry. Then `<space>-names`.
    fn phandle_array(&mut self, node: &'a Node, p: &'a Property, spec: &PropSpec) -> Option<usize> {
        let space = binding::space(&p.name, Some(spec))?;
        let cells: Vec<&Cell> = binding::cells(p).collect();
        let cells_prop = format!("#{space}-cells");
        let (mut i, mut entries) = (0, 0);
        while i < cells.len() {
            let r = match cells[i] {
                Cell::Num(0) => {
                    entries += 1;
                    i += 1;
                    continue;
                }
                Cell::Ref(r) => r,
                _ => return None, // not a phandle: a wrong count before it was reported
            };
            let target = self.resolve(r)?; // reported by `refs`
            let Some(n) = binding::num(target, &cells_prop).and_then(|n| usize::try_from(n).ok())
            else {
                self.prop_problem(
                    Severity::Error,
                    Check::Reference,
                    node,
                    p,
                    format!(
                        "{} {}: {} has no {cells_prop}",
                        who(node),
                        p.name,
                        who(target)
                    ),
                    format!(
                        "edtlib reads the cell count of each {} entry from the target's \
                         {cells_prop} and stops the build when the target has none.",
                        p.name
                    ),
                    format!(
                        "point {} at a {space} provider, or add `{cells_prop} = <n>;` to {} in {}",
                        p.name,
                        who(target),
                        place(target.origin.as_ref())
                    ),
                );
                return None;
            };
            let next = cells[i + 1..]
                .iter()
                .position(|c| matches!(c, Cell::Ref(_)))
                .map_or(cells.len(), |k| i + 1 + k);
            let have = next - i - 1;
            let extra_zeros = cells[i + 1..next]
                .iter()
                .skip(n)
                .all(|c| matches!(c, Cell::Num(0)));
            if have < n || !extra_zeros {
                let names = (self.node_binding(target))
                    .and_then(|b| b.cells(&space))
                    .filter(|names| names.len() == n)
                    .unwrap_or_else(|| vec!["cell".into(); n]);
                self.prop_problem(
                    Severity::Error,
                    Check::Reference,
                    node,
                    p,
                    format!(
                        "{} {} entry has {have} cells, {} {cells_prop} is {n}",
                        who(node),
                        p.name,
                        who(target)
                    ),
                    format!(
                        "Each {} entry is a phandle and then exactly {cells_prop} cells of its \
                         target; a wrong count shifts every later entry, so edtlib fails or \
                         the driver reads wrong values.",
                        p.name
                    ),
                    format!(
                        "write the entry as `<&{r} {}>` in {}",
                        names.join(" "),
                        place(p.origin.as_ref())
                    ),
                );
                return None;
            }
            entries += 1 + (have - n);
            i = next;
        }
        self.names(node, &space, entries);
        Some(entries)
    }

    /// `<base>-names` must name every entry (edtlib's `_add_names`).
    fn names(&mut self, node: &'a Node, base: &str, entries: usize) {
        let Some(p) = node.prop(&format!("{base}-names")) else {
            return;
        };
        let have = p.strs().count();
        if have == entries {
            return;
        }
        self.prop_problem(
            Severity::Error,
            Check::Binding,
            node,
            p,
            format!("{} has {have} names for {entries} entries", p.name),
            format!(
                "edtlib gives each {base} entry the name at the same index of {} and stops the \
                 build when the counts differ.",
                p.name
            ),
            format!(
                "give {} exactly {entries} strings, in {}",
                p.name,
                place(p.origin.as_ref())
            ),
        );
    }

    /// Unknown labels and paths; references from an okay node to a node that is not okay. A
    /// "reserved" node is enabled by another core or domain (Zephyr's devicetree docs), so a
    /// property referencing it is by design; `/chosen` and `/aliases` still get no device for it.
    /// Zephyr's power management takes only the okay states of a power state list, and a nexus
    /// map such as `gpio-map` lists every pin of a connector, so a disabled node there is fine.
    fn refs(&mut self, node: &'a Node, okay: bool) {
        let named = matches!(node.path.as_str(), "/chosen" | "/aliases");
        let states = [
            "cpu-power-states",
            "zephyr,disabling-power-states",
            "onoff-power-states",
        ];
        for p in &node.props {
            let okay = okay && !states.contains(&p.name.as_str()) && !p.name.ends_with("-map");
            let mut refs = p.refs();
            if named {
                refs.extend(p.strs().filter(|s| s.starts_with('/')));
            }
            let mut seen = HashSet::new();
            refs.retain(|r| seen.insert(*r));
            for r in refs {
                match self.resolve(r) {
                    None => self.unknown(node, p, r),
                    Some(t) if t.status() == "reserved" && !named => {}
                    Some(t) if okay && !t.okay() => self.disabled(node, p, t),
                    Some(_) => {}
                }
            }
        }
    }

    fn unknown(&mut self, node: &'a Node, p: &'a Property, r: &str) {
        let (what, spelled, define) = if r.starts_with('/') {
            ("path", format!("&{{{r}}}"), "add a node at that path")
        } else {
            (
                "label",
                format!("&{r}"),
                "add the label to the node you meant",
            )
        };
        self.prop_problem(
            Severity::Error,
            Check::Reference,
            node,
            p,
            format!("{spelled} unknown {what}"),
            format!(
                "No node has the {what} {r}, so {} cannot be resolved; dtc and edtlib stop the \
                 build.",
                p.name
            ),
            format!(
                "fix the spelling of {spelled} in {}, or {define}",
                place(p.origin.as_ref())
            ),
        );
    }

    fn disabled(&mut self, node: &'a Node, p: &'a Property, target: &'a Node) {
        let state = target.status();
        if !matches!(node.path.as_str(), "/chosen" | "/aliases") {
            let has = format!(
                "Zephyr has no device for it; DEVICE_DT_GET on it fails to link, or the driver of \
                 {} runs without it",
                who(node)
            );
            let r = refers(
                Severity::Warning,
                node,
                p,
                target,
                target,
                &has,
                self.overlay,
            );
            self.out.push(r);
        } else {
            let read = match node.path.as_str() {
                "/chosen" => format!("DT_CHOSEN({})", crate::usage::ident(&p.name)),
                _ => format!("DT_ALIAS({})", crate::usage::ident(&p.name)),
            };
            let owner = match state {
                "reserved" => " (reserved: another core or domain owns it)",
                _ => "",
            };
            self.prop_problem(
                Severity::Warning,
                Check::Reference,
                node,
                p,
                format!(
                    "{} {} points to {state} {}",
                    &node.path[1..],
                    p.name,
                    who(target)
                ),
                format!(
                    "Zephyr makes devices only for okay nodes, so {}{owner} has none. Code that \
                     reads {} with DEVICE_DT_GET({read}) fails to link (undefined \
                     __device_dts_ord_N); a build whose code does not read it is not affected.",
                    who(target),
                    p.name
                ),
                match state {
                    "reserved" => format!("point {} at an okay node", p.name),
                    _ => format!(
                        "if code reads {0}: {1}, or point {0} at an okay node",
                        p.name,
                        enable(target, self.overlay)
                    ),
                },
            );
        }
        self.last_edit((state != "reserved").then(|| Edit::Enable(target.path.clone())));
    }

    /// The exact change that fixes the problem just found.
    fn last_edit(&mut self, edit: Option<Edit>) {
        if let Some(p) = self.out.last_mut() {
            p.edit = edit;
        }
    }

    fn resolve(&self, r: &str) -> Option<&'a Node> {
        let n = match r.starts_with('/') {
            true => self.doc.find_path(r),
            false => self.doc.find_label(r),
        };
        n.filter(|n| n.path.starts_with('/'))
    }

    #[allow(clippy::too_many_arguments)]
    fn prop_problem(
        &mut self,
        severity: Severity,
        kind: Check,
        node: &Node,
        p: &Property,
        message: String,
        why: String,
        fix: String,
    ) {
        self.out.push(Problem {
            severity,
            kind,
            node: node.path.clone(),
            property: Some(p.name.clone()),
            message,
            why,
            fix,
            at: p.origin.clone(),
            row: p.row,
            edit: None,
            chain: Vec::new(),
        });
    }
}

/// Whether the kernel takes property `name` as naming a supplier, by its own list,
/// `of_supplier_bindings` in drivers/of/property.c: `Some(true)` for the three it marks optional,
/// which fw_devlink does not wait for, and for `clocks`, whose `-ENOENT` on a disabled provider
/// drivers often accept through `clk_get_optional`. `remote-endpoint` is left out, since
/// of_graph's lookups skip a remote that is not available, and `post-init-providers` and
/// `interrupt-map` too: the first makes no wait, the second is a nexus map. `interrupts` goes by
/// its interrupt parent.
fn supplier(name: &str) -> Option<bool> {
    const REQUIRED: [&str; 22] = [
        "interconnects",
        "mboxes",
        "io-channels",
        "io-backends",
        "power-domains",
        "hwlocks",
        "extcon",
        "nvmem-cells",
        "phys",
        "wakeup-parent",
        "pwms",
        "resets",
        "leds",
        "backlight",
        "panel",
        "msi-parent",
        "access-controllers",
        "pses",
        "power-supplies",
        "mmc-pwrseq",
        "gpio",
        "gpios",
    ];
    let pinctrl = name
        .strip_prefix("pinctrl-")
        .and_then(|n| n.parse::<u32>().ok());
    let suffix = name.ends_with("-supply") || name.ends_with("-gpio") || name.ends_with("-gpios");
    match name {
        "clocks" | "iommus" | "iommu-map" | "dmas" => Some(true),
        _ if REQUIRED.contains(&name) || pinctrl.is_some() => Some(false),
        "interrupts-extended" => Some(false),
        _ if suffix && !name.ends_with(",nr-gpios") => Some(false),
        _ => None,
    }
}

/// A kernel tree's enabled nodes that name a node that is not okay, or one inside such a node,
/// through a property the kernel takes as naming a supplier (see [`supplier`]): the kernel makes
/// no device for that node, so what it provides is never registered and the driver cannot get
/// it: the getter defers (regulators, resets, GPIOs) or refuses at once (clocks, a phy that is
/// off). A warning, a note for a supplier the kernel marks optional. A CPU gets no driver that
/// waits, and a clock controller's clocks are its parents, which the clock core leaves orphaned
/// rather than waiting for.
pub fn suppliers(doc: &Doc) -> Vec<Problem> {
    let mut out = Vec::new();
    for (chain, okay) in crate::conflict::nodes(doc) {
        let node = chain[chain.len() - 1];
        if !okay || node.path.starts_with("/__") || node.path.starts_with("/cpus/") {
            continue;
        }
        let parents = node.prop("#clock-cells").is_some();
        let hog = node.prop("gpio-hog").is_some();
        let mut named: Vec<(&Property, &Node, bool)> = Vec::new();
        for p in &node.props {
            let skip = match p.name.as_str() {
                "clocks" => parents,
                "gpio" | "gpios" => hog,
                _ => false,
            };
            if let Some(optional) = supplier(&p.name).filter(|_| !skip) {
                let to = p
                    .refs()
                    .into_iter()
                    .filter_map(|r| crate::binding::target(doc, r));
                named.extend(to.map(|t| (p, t, optional)));
            }
        }
        // An interrupt goes to the interrupt parent, the node's own or one above it.
        let irq = node
            .prop("interrupts")
            .filter(|_| node.prop("interrupts-extended").is_none());
        if let Some(p) = irq {
            named.extend(crate::binding::interrupt_parent(&chain, doc).map(|t| (p, t, false)));
        }
        let mut seen = HashSet::new();
        for (p, target, optional) in named {
            let Some(off) = crate::effect::off(doc, target) else {
                continue;
            };
            if !seen.insert((&p.name, &target.path)) {
                continue;
            }
            let (name, of) = (&p.name, who(node));
            let (severity, then) = match optional {
                false => (
                    Severity::Warning,
                    format!(
                        "the driver of {of} cannot get its {name}, so it does not probe, or runs without it"
                    ),
                ),
                true if name == "clocks" => (
                    Severity::Note,
                    format!(
                        "drivers often take {name} as optional, so the driver of {of} may run without it"
                    ),
                ),
                true => (
                    Severity::Note,
                    format!(
                        "the kernel takes {name} as optional, so the driver of {of} may run without it"
                    ),
                ),
            };
            let has = format!("the kernel makes no device for it; {then}");
            out.push(refers(
                severity,
                node,
                p,
                target,
                off,
                &has,
                "the board's .dts",
            ));
        }
    }
    out
}

/// An okay node's reference through `p` to `target`, which is not okay or lies inside `off` that
/// is not, as the Zephyr and kernel reference checks word it: `has` says what the system makes
/// of `off` and what follows for the driver, `place` where to enable it.
fn refers(
    severity: Severity,
    node: &Node,
    p: &Property,
    target: &Node,
    off: &Node,
    has: &str,
    place: &str,
) -> Problem {
    let state = off.status();
    let whom = match off.path == target.path {
        true => format!("{state} {}", who(target)),
        false => format!("{} inside {state} {}", who(target), who(off)),
    };
    Problem {
        severity,
        kind: Check::Reference,
        node: node.path.clone(),
        property: Some(p.name.clone()),
        message: format!("okay {} references {whom} ({})", who(node), p.name),
        why: format!("{} is {state}, so {has}.", who(off)),
        fix: format!(
            "{}, or remove {} from {}",
            enable(off, place),
            p.name,
            who(node)
        ),
        at: p.origin.clone(),
        row: p.row,
        edit: None,
        chain: Vec::new(),
    }
}

fn enable(n: &Node, place: &str) -> String {
    format!(
        "enable it with `{} {{ status = \"okay\"; }};` in {place}",
        n.reference()
    )
}

/// A property edtlib accepts on any node without a binding declaring it.
pub fn implicit(name: &str) -> bool {
    const ALLOWED: [&str; 8] = [
        "compatible",
        "status",
        "ranges",
        "dma-ranges",
        "phandle",
        "interrupt-parent",
        "interrupts-extended",
        "device_type",
    ];
    name.ends_with("-controller") || name.starts_with('#') || ALLOWED.contains(&name)
}

/// The one name of `declared` that `name` misspells: the same with `-` for `_` or another case,
/// else the only one at the fewest edits, at most two, from a name of five letters or more.
fn close<'a>(name: &str, declared: impl Iterator<Item = &'a String>) -> Option<&'a String> {
    let norm = |s: &str| s.to_lowercase().replace('_', "-");
    let mut best: Vec<(usize, &String)> = declared
        .map(|d| (strsim::levenshtein(&norm(name), &norm(d)), d))
        .filter(|(n, _)| *n == 0 || (*n <= 2 && name.len() >= 5))
        .collect();
    best.sort();
    match best.as_slice() {
        [(a, d), (b, _), ..] if a < b => Some(d),
        [(_, d)] => Some(d),
        _ => None,
    }
}

/// The node as people name it: its first label, else its name.
pub fn who(n: &Node) -> &str {
    n.labels.first().unwrap_or(&n.name)
}

pub(crate) fn place(o: Option<&Origin>) -> String {
    o.map_or("the source".into(), |o| {
        format!("{}:{}", crate::slashed(&o.file), o.line)
    })
}

fn file_name(b: &Binding) -> String {
    b.path
        .file_name()
        .map_or("its binding".into(), |f| f.to_string_lossy().into_owned())
}

/// How a value of a binding type is written, for fixes.
fn hint(kind: &str) -> &'static str {
    match kind {
        "int" => "<n>",
        "array" => "<n n ...>",
        "uint8-array" => "[00 11 ...]",
        "string" => "\"...\"",
        "string-array" => "\"...\", \"...\"",
        "phandle" => "<&label>",
        "phandles" => "<&label &label ...>",
        "phandle-array" => "<&label cell ...>",
        "path" => "&label",
        _ => "<...>",
    }
}

fn show_list(items: &[Yaml]) -> String {
    let mut s = String::new();
    for (i, y) in items.iter().enumerate() {
        if i == 8 {
            s += ", ...";
            break;
        }
        let sep = if i == 0 { "" } else { ", " };
        let _ = match y {
            Yaml::Str(t) => write!(s, "{sep}\"{t}\""),
            y => write!(s, "{sep}{y}"),
        };
    }
    s
}

/// dtlib's `Property.type` for the value as written.
fn dt_type(p: &Property) -> DtType {
    let v = &p.value;
    if v.is_empty() {
        return DtType::Empty;
    }
    if v.iter().all(|x| matches!(x, Piece::Str(_))) {
        return if v.len() == 1 {
            DtType::Str
        } else {
            DtType::Strs
        };
    }
    match v.as_slice() {
        [Piece::Bytes(_)] | [Piece::Cells { bits: 8, .. }] => return DtType::Bytes,
        [Piece::Ref(_)] => return DtType::Path,
        _ => {}
    }
    if !v.iter().all(|x| matches!(x, Piece::Cells { bits: 32, .. })) {
        return DtType::Compound;
    }
    let cells: Vec<&Cell> = binding::cells(p).collect();
    let refs = cells.iter().filter(|c| matches!(c, Cell::Ref(_))).count();
    let single = v.len() == 1 && cells.len() == 1;
    match refs {
        0 if single => DtType::Num,
        0 => DtType::Nums,
        r if r == cells.len() && single => DtType::Phandle,
        r if r == cells.len() => DtType::Phandles,
        _ => DtType::PhandlesAndNums,
    }
}

/// Whether edtlib reads a value of type `t` as binding type `kind` (`_prop_val`).
fn accepts(kind: &str, t: DtType) -> bool {
    use DtType::*;
    match kind {
        "boolean" => t == Empty,
        "int" => t == Num,
        "array" => matches!(t, Num | Nums),
        "uint8-array" => t == Bytes,
        "string" => t == Str,
        "string-array" => matches!(t, Str | Strs),
        "phandle" => t == Phandle,
        "phandles" => matches!(t, Phandle | Phandles),
        "phandle-array" => matches!(t, Phandle | Phandles | PhandlesAndNums),
        "path" => matches!(t, Path | Str),
        _ => true,
    }
}

/// The numbers or strings of an `int`, `array`, `string` or `string-array` value; `None` when a
/// cell is an expression this module does not evaluate.
fn values<'a>(p: &'a Property, kind: &str) -> Option<Vec<Val<'a>>> {
    match kind {
        "string" | "string-array" => Some(p.strs().map(Val::Str).collect()),
        "int" | "array" => binding::cells(p)
            .map(|c| match c {
                Cell::Num(n) => i64::try_from(*n).ok().map(Val::Int),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::parse;
    use std::fs;
    use std::time::Instant;

    /// Each check serializes as the group name the text and the Problems panel print.
    #[test]
    fn check_names_agree() {
        use Check::*;
        for c in [
            Binding, Reference, Dtc, Schema, Conflict, Override, Boot, Build,
        ] {
            assert_eq!(serde_json::to_value(c).unwrap(), c.to_string());
        }
        assert_eq!(Boot.to_string(), "boot");
    }

    const OVERLAY: &str = "app/boards/stm32mp135f_dk.overlay";

    fn index() -> Option<binding::Index> {
        Some(binding::Index::new(&[crate::workspace_dir(
            "zephyr/dts/bindings",
        )?]))
    }

    fn fixture(name: &str) -> String {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::read_to_string(dir.join(name)).unwrap()
    }

    /// [`check`] and the conflicts, as [`crate::project::Project::check`] runs them.
    fn run(index: &binding::Index, doc: &Doc) -> Vec<Problem> {
        let found = index.found(doc);
        let all = |c: &str| found.get(c).map_or(&[][..], Vec::as_slice);
        let mut out = check(doc, index, Path::new(OVERLAY));
        out.extend(crate::conflict::problems(doc, &|n| {
            binding::shown(n, doc, &all)
        }));
        out.sort_by_key(|p| (p.row, p.severity));
        out
    }

    #[test]
    fn real_zephyr_dts() {
        let start = Instant::now();
        let Some(index) = index() else { return };
        eprintln!("binding index: {:?}", start.elapsed());
        let doc = parse(&fixture("zephyr.dts"));
        let problems = run(&index, &doc);
        for p in &problems {
            eprintln!("{:?} {:?} {} {}", p.severity, p.kind, p.node, p.message);
        }
        // crc is disabled in stm32mp13.dtsi while the dtsi's /chosen names it. The board wires
        // its red LED and user button to PA13, gives PF6 to both spi5 and the second Ethernet
        // MAC, and makes SYSRAM 112 KiB, 16 KiB into the Ethernet RAM above it.
        let found: Vec<(Severity, &str)> = problems
            .iter()
            .map(|p| (p.severity, p.message.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (
                    Severity::Warning,
                    "chosen zephyr,crc points to disabled crc"
                ),
                (Severity::Error, "PF6 is also spi5's pin (NSS)"),
                (Severity::Error, "PA13 is also user_button's pin (gpios)"),
                (Severity::Warning, "eth_ram overlaps sysram at 0x2fff8000"),
            ]
        );
    }

    /// The H5 and nRF54H20 builds: edtlib checks required properties on okay nodes only (H5 usart1
    /// is disabled and has no pinctrl); a chosen node no code reads is harmless; "reserved" means
    /// another core owns the node, so a reference to it is by design.
    #[test]
    fn big_trees() {
        let Some(index) = index() else { return };
        let problems = |name| {
            let (_, build) = crate::big_build(name)?;
            let doc = parse(&fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap());
            Some(run(&index, &doc))
        };
        if let Some(h5) = problems("stm32h5f5j_dk-all") {
            let usart1 = h5.iter().filter(|p| p.node.contains("serial@40013800"));
            assert_eq!(usart1.count(), 0);
            let crc = h5
                .iter()
                .find(|p| p.message.contains("zephyr,crc"))
                .unwrap();
            assert_eq!(crc.message, "chosen zephyr,crc points to disabled crc");
            assert!(crc.why.contains("not affected"), "{}", crc.why);
            assert!(
                crc.fix.starts_with("if code reads zephyr,crc: "),
                "{}",
                crc.fix
            );
        }
        if let Some(nrf) = problems("nrf54h20dk-all") {
            let messages: Vec<&str> = nrf.iter().map(|p| p.message.as_str()).collect();
            assert!(
                !messages.iter().any(|m| m.contains("reserved")),
                "{messages:#?}"
            );
            assert!(messages.contains(&"aliases watchdog0 points to disabled cpuapp_wdt010"));
        }
    }

    /// (severity, kind, node, property, origin file, origin line) of each problem.
    type Seen = (Severity, Check, String, String, String, usize);

    fn seen(problems: &[Problem]) -> Vec<Seen> {
        problems
            .iter()
            .map(|p| {
                let at = p.at.clone().unwrap();
                let prop = p.property.clone().unwrap_or_default();
                let file = at.file.display().to_string();
                (p.severity, p.kind, p.node.clone(), prop, file, at.line)
            })
            .collect()
    }

    fn row(
        severity: Severity,
        kind: Check,
        node: &str,
        prop: &str,
        file: &str,
        line: usize,
    ) -> Seen {
        (severity, kind, node.into(), prop.into(), file.into(), line)
    }

    #[test]
    fn known_faults() {
        let Some(index) = index() else { return };
        let src = fixture("faults.dts");
        let doc = parse(&src);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        let problems = run(&index, &doc);
        use Check::*;
        use Severity::*;
        let soc = "zephyr/dts/arm/st/mp13/stm32mp13.dtsi";
        assert_eq!(
            seen(&problems),
            [
                row(Warning, Reference, "/chosen", "zephyr,console", OVERLAY, 4),
                row(Error, Reference, "/chosen", "zephyr,shell-uart", OVERLAY, 5),
                row(
                    Error,
                    Binding,
                    "/soc/serial@40010000",
                    "parity",
                    OVERLAY,
                    14
                ),
                row(
                    Error,
                    Reference,
                    "/soc/serial@40011000",
                    "clocks",
                    OVERLAY,
                    30
                ),
                row(Warning, Reference, "/soc/i2c@40012000", "dmas", OVERLAY, 40),
                row(
                    Error,
                    Conflict,
                    "/soc/serial@4c000000",
                    "pinctrl-0",
                    OVERLAY,
                    23
                ),
                row(
                    Error,
                    Binding,
                    "/soc/serial@4c000000",
                    "resets",
                    OVERLAY,
                    21
                ),
            ],
            "{problems:#?}"
        );
        // The row is the line in the checked text.
        let line = |needle: &str| src.lines().position(|l| l.contains(needle)).unwrap();
        assert_eq!(problems[2].row, line("parity = \"bogus\""));
        assert_eq!(
            problems[6].row,
            line("in app/boards/stm32mp135f_dk.overlay:21")
        );
        let p = |i: usize| (&problems[i].message, &problems[i].fix);
        assert_eq!(p(0).0, "chosen zephyr,console points to disabled uart5");
        assert_eq!(p(1).0, "&spi9 unknown label");
        assert_eq!(p(2).0, "parity \"bogus\" not in enum");
        assert!(
            p(2).1
                .contains("\"none\", \"odd\", \"even\", \"mark\", \"space\"")
        );
        assert_eq!(
            p(3).0,
            "uart5 clocks entry has 3 cells, rcc #clock-cells is 2"
        );
        assert!(p(3).1.contains("`<&rcc bus bits>`"));
        assert_eq!(p(4).0, "okay i2c1 references disabled dma1 (dmas)");
        assert!(
            p(4).1
                .contains(&format!("`&dma1 {{ status = \"okay\"; }};` in {OVERLAY}"))
        );
        assert_eq!(p(5).0, "PD6 is also uart4's pin (TX)");
        assert!(
            p(5).1
                .contains(&format!("disable one of the two, at {OVERLAY}:23"))
        );
        assert_eq!(
            p(6).0,
            "usart1 missing required resets (st,stm32-uart.yaml)"
        );
        assert!(p(6).1.contains(&format!("&usart1 block in {OVERLAY}:21")));
        assert!(problems.iter().all(|p| !p.why.is_empty()));
        // A disabled node referenced from an okay one: enabling it is the exact fix.
        let edits: Vec<_> = problems.iter().map(|p| p.edit.clone()).collect();
        let enable = |p: &str| Some(Edit::Enable(p.into()));
        assert_eq!(edits[0], enable("/soc/serial@40011000"));
        assert_eq!(edits[4], enable("/soc/dma@48000000"));
        assert!(edits[1].is_none() && edits[2].is_none() && edits[5].is_none());
        assert!(!seen(&problems).iter().any(|s| s.4 == soc));
    }

    /// Type, const, undeclared property, names count, missing #cells, bus choice, no binding,
    /// an alias path.
    #[test]
    fn other_rules() {
        let Some(index) = index() else { return };
        let src = r#"/dts-v1/;
/ {
	aliases {
		a = "/nope";                  /* in a.dts:3 */
	};
	soc {
		compatible = "simple-bus";    /* in a.dts:6 */
		#address-cells = < 0x1 >;     /* in a.dts:7 */
		#size-cells = < 0x1 >;        /* in a.dts:8 */
		ranges;                       /* in a.dts:9 */
		u: serial@1000 {
			compatible = "st,stm32-uart";  /* in a.dts:11 */
			reg = < 0x1000 0x400 >;        /* in a.dts:12 */
			clocks = < &u 0x1 >;           /* in a.dts:13 */
			resets = < &u 0x1 >;           /* in a.dts:14 */
			interrupts = < 0x1 >;          /* in a.dts:15 */
			pinctrl-0 = < >;               /* in a.dts:16 */
			pinctrl-names = "a", "b";      /* in a.dts:17 */
			current-speed = "fast";        /* in a.dts:18 */
			foo-bar = < 0x1 >;             /* in a.dts:19 */
			status = "disabled";           /* in a.dts:20 */
		};
		i2c@2000 {
			compatible = "st,stm32-i2c-v2"; /* in a.dts:23 */
			#address-cells = < 0x1 >;       /* in a.dts:24 */
			#size-cells = < 0x1 >;          /* in a.dts:25 */
			status = "disabled";            /* in a.dts:26 */
			sensor@68 {
				compatible = "invensense,icm42670p"; /* in a.dts:28 */
				reg = < 0x68 >;                      /* in a.dts:29 */
				status = "okay";                     /* in a.dts:30 */
			};
		};
		x@3000 {
			compatible = "no,such-device"; /* in a.dts:34 */
		};
	};
};
"#;
        let doc = parse(src);
        let problems = run(&index, &doc);
        let sensor = "/soc/i2c@2000/sensor@68";
        let (on_sensor, rest): (Vec<&Problem>, Vec<&Problem>) =
            problems.iter().partition(|p| p.node == sensor);
        let found: Vec<(&str, &str)> = rest
            .iter()
            .map(|p| (p.property.as_deref().unwrap_or(""), p.message.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("a", "&{/nope} unknown path"),
                ("clocks", "u clocks: u has no #clock-cells"),
                ("resets", "u resets: u has no #reset-cells"),
                ("pinctrl-names", "pinctrl-names has 2 names for 1 entries"),
                ("current-speed", "current-speed should be int"),
                ("foo-bar", "foo-bar not declared in st,stm32-uart.yaml"),
                ("#size-cells", "#size-cells must be 0"),
                ("compatible", "no binding for \"no,such-device\""),
            ],
            "{problems:#?}"
        );
        assert_eq!(rest[1].at.as_ref().unwrap().line, 13);
        // The okay sensor under an I2C controller gets the `on-bus: i2c` variant of its binding;
        // the SPI one would also want spi-max-frequency.
        assert!(!on_sensor.is_empty());
        assert!(
            on_sensor
                .iter()
                .all(|p| p.message.contains("icm42670p-i2c.yaml"))
        );
    }

    /// A disabled power state in a power state list and a disabled port in a nexus map are by
    /// design; a disabled clock is not, unless the node that takes it sits under a disabled node,
    /// and it is noted once however often the property names it.
    #[test]
    fn disabled_references_by_design() {
        let Some(index) = index() else { return };
        let doc = parse(
            r#"/ {
	off: gpio { gpio-controller; #gpio-cells = < 2 >; status = "disabled"; };
	on: on { };
	idle: idle { compatible = "zephyr,power-state"; status = "disabled"; };
	cpu { cpu-power-states = < &idle >; zephyr,disabling-power-states = < &idle >; };
	header { gpio-map = < 0 0 &off 0 0 >; clocks = < &off &on &off >; };
	fmeas { status = "disabled"; source { clocks = < &off >; }; };
};"#,
        );
        let found: Vec<String> = (run(&index, &doc).into_iter())
            .filter(|p| p.kind == Check::Reference)
            .map(|p| p.message)
            .collect();
        assert_eq!(found, ["okay header references disabled off (clocks)"]);
    }

    /// A kernel tree's supplier that is off: a warning for a wait, a note for an optional one,
    /// once per property and supplier, through an inherited interrupt parent and into a node
    /// inside a disabled one; nothing for a CPU, a clock controller's parents, a hog, a disabled
    /// consumer or a property the kernel does not take as a supplier.
    #[test]
    fn kernel_suppliers() {
        let doc = parse(
            r#"/ {
	cpus { cpu@0 { clocks = < &clk >; }; };
	clk: clk { #clock-cells = < 0 >; status = "disabled"; };
	gpio: gpio { gpio-controller; #gpio-cells = < 2 >; interrupt-controller; status = "disabled";
		hog { gpio-hog; gpios = < 1 0 >; }; };
	dma: dma { #dma-cells = < 1 >; status = "disabled"; };
	pctl: pinctrl { status = "disabled"; uart_pins: pins { }; };
	rcc: rcc { #clock-cells = < 1 >; clocks = < &clk >; };
	bus { interrupt-parent = < &gpio >;
		uart { clocks = < &clk &clk >; dmas = < &dma 1 >; pinctrl-0 = < &uart_pins >;
			interrupts = < 4 >; reset-gpios = < &gpio 1 0 >; foo = < &clk >; };
	};
	off { status = "disabled"; clocks = < &clk >; };
};"#,
        );
        let all = suppliers(&doc);
        assert_eq!(
            all[0].why,
            "clk is disabled, so the kernel makes no device for it; drivers often take \
             clocks as optional, so the driver of uart may run without it."
        );
        let found: Vec<(Severity, String)> =
            (all.into_iter()).map(|p| (p.severity, p.message)).collect();
        let w = |m: &str| (Severity::Warning, m.to_string());
        let n = |m: &str| (Severity::Note, m.to_string());
        assert_eq!(
            found,
            [
                n("okay uart references disabled clk (clocks)"),
                n("okay uart references disabled dma (dmas)"),
                w("okay uart references uart_pins inside disabled pctl (pinctrl-0)"),
                w("okay uart references disabled gpio (reset-gpios)"),
                w("okay uart references disabled gpio (interrupts)"),
            ]
        );
    }

    /// A misspelt property: `_` for `-` or another case, else one or two letters off a long name,
    /// when no other declared name is as close.
    #[test]
    fn close_names() {
        let names: Vec<String> = ["current-speed", "parity", "stop-bits", "data-bits"]
            .map(String::from)
            .into();
        let to = |n: &str| close(n, names.iter()).map(String::as_str);
        assert_eq!(to("current_speed"), Some("current-speed"));
        assert_eq!(to("Parity"), Some("parity"));
        assert_eq!(to("curent-sped"), Some("current-speed"));
        assert_eq!(to("pariti"), Some("parity"));
        // Two at one edit, a short name, nothing near.
        let two = ["clock-a", "clock-b"].map(String::from);
        assert_eq!(close("clock-c", two.iter()), None);
        assert_eq!(to("par"), None);
        assert_eq!(to("foo-bar"), None);
    }

    #[test]
    fn dtc_lines_map_to_origins() {
        let text = "/dts-v1/;\n\n/* node '/' defined in a.dts:1 */\n/ {\n\
                    \t#address-cells = < 0x1 >; /* in a.dts:2 */\n\
                    \t#size-cells = < 0x1 >;    /* in a.dts:3 */\n\n\
                    \t/* node '/memory@c0000000' defined in board.dts:7 */\n\
                    \tmemory@c0000000 {\n\
                    \t\tdevice_type = \"memory\"; /* in board.dts:8 */\n\
                    \t};\n};\n";
        let doc = parse(text);
        let stderr = "<stdin>:9.18-11.4: ERROR (unit_address_vs_reg): /memory@c0000000: node has a unit name, but no reg or ranges property\n\
                      <stdin>:10.3-26: Warning (device_type_is_memory): /memory@c0000000:device_type: made up\n\
                      ERROR: Input tree has errors, aborting (use -f to force output)\n\
                      Error: <stdin>:6.2-3 syntax error\n\
                      /dev/null: Warning (spi_bus_reg): Failed prerequisite 'spi_bus_bridge'\n\
                      FATAL ERROR: Unable to parse input tree\n";
        let problems = dtc_problems(&doc, stderr, true);
        let found: Vec<(Severity, &str, Option<&str>, usize, String)> = problems
            .iter()
            .map(|p| {
                let at = p.at.as_ref().unwrap();
                let at = format!("{}:{}", at.file.display(), at.line);
                (
                    p.severity,
                    p.node.as_str(),
                    p.property.as_deref(),
                    p.row,
                    at,
                )
            })
            .collect();
        use Severity::*;
        assert_eq!(
            found,
            [
                (Error, "/memory@c0000000", None, 8, "board.dts:7".into()),
                (
                    Warning,
                    "/memory@c0000000",
                    Some("device_type"),
                    9,
                    "board.dts:8".into()
                ),
                (Error, "/", None, 5, "a.dts:3".into()),
            ]
        );
        assert!(
            problems[0]
                .message
                .starts_with("unit_address_vs_reg: node has a unit name")
        );
        assert!(problems[0].why.contains("-E unit_address_vs_reg"));
        assert!(problems[0].fix.ends_with("in board.dts:7"));
        assert!(problems[1].why.contains("device_type_is_memory"));
        assert_eq!(problems[2].message, "syntax: syntax error");
        // dtc on a blob names its output for want of a source line, and a tree that is not
        // Zephyr's has no zephyr.dts to name.
        let blob = "<stdout>: Warning (unique_unit_address): /memory@c0000000: duplicate\n";
        let blob = &dtc_problems(&parse(&text.replace("/*", "//")), blob, false)[0];
        assert_eq!(
            (blob.severity, blob.node.as_str(), blob.row, &blob.at),
            (Warning, "/memory@c0000000", 8, &None)
        );
        assert_eq!(blob.why, "dtc's unique_unit_address check reports this.");
        assert!(
            blob.fix.ends_with("in the source of the tree"),
            "{}",
            blob.fix
        );

        if std::process::Command::new("dtc")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("dtc missing, live run skipped");
            return;
        }
        let zephyr = build::DTC_FLAGS.map(String::from);
        let dtc = |doc: &Doc, text| dtc(doc, text, None, Path::new("dtc"), &zephyr, true);
        let live = dtc(&doc, text).unwrap();
        assert_eq!(live.len(), 1, "{live:#?}");
        assert_eq!(live[0].at.as_ref().unwrap().file, Path::new("board.dts"));
        let ok = "/dts-v1/;\n/ {\n\t#address-cells = <1>;\n\t#size-cells = <1>;\n};\n";
        assert!(dtc(&parse(ok), ok).unwrap().is_empty());
        // A label named like a phandle property, in the node `dtc -@` adds after its checks.
        let symbols = "/dts-v1/;\n/ {\n\tc { };\n\t__symbols__ { clocks = \"/c\"; };\n};\n";
        assert!(dtc(&parse(symbols), symbols).unwrap().is_empty());
    }

    /// A compatible with one binding per bus: the cell names of a wrong entry and the conflict check
    /// read the binding for the bus each node sits on, as the Files block shows it, even when the
    /// node comes after the reference in the tree.
    #[test]
    fn bus_binding_names_cells() {
        let dir = std::env::temp_dir().join(format!("{}-bus-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let files = [
            ("t,i2c.yaml", "compatible: \"t,i2c\"\nbus: i2c\n"),
            ("t,spi.yaml", "compatible: \"t,spi\"\nbus: spi\n"),
            (
                "t,led.yaml",
                "compatible: \"t,led\"\nproperties:\n  gpios: {type: phandle-array}\n",
            ),
            (
                "t,exp.yaml",
                "compatible: \"t,exp\"\non-bus: spi\ngpio-cells: [a, b]\n\
                 interrupt-cells: [irq, sense]\n",
            ),
            (
                "t,exp-i2c.yaml",
                "compatible: \"t,exp\"\non-bus: i2c\ngpio-cells: [pin, flags]\n\
                 interrupt-cells: [irq, flags]\n",
            ),
        ];
        for (name, text) in files {
            fs::write(dir.join(name), text).unwrap();
        }
        let index = binding::Index::new(std::slice::from_ref(&dir));
        let doc = parse(
            "/dts-v1/;
/ {
	#address-cells = <1>;
	#size-cells = <1>;
	led { compatible = \"t,led\"; gpios = <&exp 1>; };
	a { compatible = \"t,a\"; interrupts-extended = <&exp 5 1>; };
	b { compatible = \"t,b\"; interrupts-extended = <&exp 5 2>; };
	led2 { compatible = \"t,led\"; gpios = <&exp2 1>; };
	c { compatible = \"t,c\"; interrupts-extended = <&exp2 5 1>; };
	d { compatible = \"t,d\"; interrupts-extended = <&exp2 5 2>; };
	i2c@1000 {
		compatible = \"t,i2c\";
		reg = <0x1000 0x10>;
		#address-cells = <1>;
		#size-cells = <0>;
		exp: exp@20 {
			compatible = \"t,exp\";
			reg = <0x20>;
			gpio-controller;
			#gpio-cells = <2>;
			interrupt-controller;
			#interrupt-cells = <2>;
		};
	};
	spi@2000 {
		compatible = \"t,spi\";
		reg = <0x2000 0x10>;
		#address-cells = <1>;
		#size-cells = <0>;
		exp2: exp@0 {
			compatible = \"t,exp\";
			reg = <0>;
			gpio-controller;
			#gpio-cells = <2>;
			interrupt-controller;
			#interrupt-cells = <2>;
		};
	};
};
",
        );
        let problems = run(&index, &doc);
        fs::remove_dir_all(&dir).unwrap();
        // The i2c binding names the cells and leaves the interrupt flags out of the line; the
        // spi one in t,exp.yaml would not.
        let led = problems.iter().find(|p| p.node == "/led").unwrap();
        assert!(led.fix.contains("<&exp pin flags>"), "{}", led.fix);
        // exp2 sits on spi: its own binding names its cells, and its sense cell stays in the line.
        let led2 = problems.iter().find(|p| p.node == "/led2").unwrap();
        assert!(led2.fix.contains("<&exp2 a b>"), "{}", led2.fix);
        let shared = problems.iter().filter(|p| p.kind == Check::Conflict);
        let shared: Vec<&str> = shared.map(|p| p.message.as_str()).collect();
        assert_eq!(shared, ["b shares interrupt 5 of exp with a"]);
    }

    /// min-len/max-len, deprecated, target-compatibles, `phandles` written as numbers, and the
    /// reg-names and interrupt-names counts, from a binding in a temporary directory.
    #[test]
    fn lengths_and_names() {
        let dir = std::env::temp_dir().join(format!("{}-len-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("t,len.yaml"),
            "compatible: \"t,len\"\nproperties:\n  reg: {type: array}\n  reg-names: {type: \
             string-array}\n  interrupts: {type: array}\n  interrupt-names: {type: \
             string-array}\n  cfg: {type: array, min-len: 8, max-len: 8}\n  bytes: {type: \
             uint8-array, max-len: 2}\n  old: {type: int, deprecated: true}\n  states: {type: \
             phandles}\n  none: {type: phandles}\n  str: {type: phandles}\n  flag: {type: \
             phandles}\n  raw: {type: phandles}\n  mem: {type: phandle, target-compatibles: \
             [\"t,mem\"]}\n",
        )
        .unwrap();
        let index = binding::Index::new(std::slice::from_ref(&dir));
        let doc = parse(
            "/dts-v1/;
/ {
	#address-cells = <1>;
	#size-cells = <1>;
	ic: ic { interrupt-controller; #interrupt-cells = <2>; };
	m: m { };
	n@1000 {
		compatible = \"t,len\";
		reg = <0x1000 0x10>;
		reg-names = \"a\", \"b\";
		interrupt-parent = <&ic>;
		interrupts = <1 2 3 4>;
		interrupt-names = \"x\";
		cfg = <0 28 8 3 3 0 1>;
		bytes = [01 02 03];
		old = <1>;
		states = <1 2>;
		none = < >;
		str = \"abc\";
		flag;
		raw = [01 02];
		mem = <&m>;
	};
};
",
        );
        let problems = run(&index, &doc);
        fs::remove_dir_all(&dir).unwrap();
        let found: Vec<(Severity, &str)> = problems
            .iter()
            .filter(|p| p.node == "/n@1000")
            .map(|p| (p.severity, p.message.as_str()))
            .collect();
        use Severity::*;
        assert_eq!(
            found,
            [
                (Error, "reg-names has 2 names for 1 entries"),
                (Error, "interrupt-names has 1 names for 2 entries"),
                (Error, "cfg has 7 entries, min-len is 8"),
                (Error, "bytes has 3 entries, max-len is 2"),
                (Warning, "old is deprecated"),
                (Error, "states should be phandles"),
                (Error, "str should be phandles"),
                (Error, "flag should be phandles"),
                (Error, "raw should be phandles"),
                (Error, "mem points to m, not \"t,mem\""),
            ],
            "{problems:#?}"
        );
    }
}
