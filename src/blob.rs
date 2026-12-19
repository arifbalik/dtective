//! Devicetree blobs (`.dtb`, `/sys/firmware/fdt`): read into the source model through the text
//! `dtc -I dtb -O dts` prints for them, so values take the types dtc guesses. [`Blob::refer`]
//! then writes the cells that are phandles as references and puts labels on the nodes.

use std::collections::HashMap;
use std::fmt::Write;

use anyhow::Context;
use dtoolkit::Property as _;
use dtoolkit::fdt::{Fdt, FdtEvent};
use indexmap::IndexMap;

use crate::binding;
use crate::linux_binding::Bindings;
use crate::source::{self, Cell, Doc, Node, Piece, Property};

/// A devicetree blob read into the source model.
#[derive(Debug, Default)]
pub struct Blob {
    /// The tree as `dtc -I dtb -O dts` prints it, without the labels dtc makes from `__symbols__`,
    /// until [`Blob::refer`] writes labels and references into it.
    pub text: String,
    /// `text` parsed, without origins; no labels and phandles as numbers until [`Blob::refer`].
    pub doc: Doc,
    /// The path of the node each phandle names, from `phandle` and `linux,phandle`.
    pub phandles: HashMap<u32, String>,
    /// Each label in `/__symbols__` and the path it names, in blob order.
    pub symbols: IndexMap<String, String>,
}

/// Read a flattened devicetree, up to the total size its header gives, so a blob dumped with
/// padding after it reads. A blob that is cut short or whose header, offsets or structure do not
/// hold together is an error, and so is one whose text does not parse, such as a property named
/// `#if`.
pub fn read(bytes: &[u8]) -> anyhow::Result<Blob> {
    let size = bytes
        .get(4..8)
        .map(|s| s.try_into().map(u32::from_be_bytes));
    let bytes = match size {
        Some(Ok(n)) => bytes.get(..n as usize).unwrap_or(bytes),
        _ => bytes,
    };
    let fdt = Fdt::new(bytes).context("not a valid devicetree blob")?;
    let mut blob = Blob::default();
    let out = &mut blob.text;
    out.push_str("/dts-v1/;\n\n");
    for r in fdt.memory_reservations() {
        let _ = writeln!(
            out,
            "/memreserve/\t{:#018x} {:#018x};",
            r.address(),
            r.size()
        );
    }
    // The paths of the open nodes, the root first.
    let mut paths: Vec<String> = Vec::new();
    for event in fdt.events() {
        match event {
            FdtEvent::BeginNode { name, depth, .. } => {
                let path = match paths.last() {
                    Some(p) => format!("{}/{name}", p.trim_end_matches('/')),
                    None => "/".to_string(),
                };
                if depth > 0 {
                    out.push('\n');
                }
                tabs(out, depth);
                out.push_str(if depth == 0 { "/" } else { name });
                out.push_str(" {\n");
                paths.push(path);
            }
            FdtEvent::Property(p) => {
                let path = paths.last().map_or("/", String::as_str);
                let (name, v) = (p.name(), p.value());
                tabs(out, paths.len());
                out.push_str(name);
                value(out, v);
                if let (Ok(cell), "phandle" | "linux,phandle") = (<[u8; 4]>::try_from(v), name) {
                    let ph = u32::from_be_bytes(cell);
                    blob.phandles.entry(ph).or_insert_with(|| path.to_string());
                }
                if path == "/__symbols__" {
                    let target = v.split(|&b| b == 0).next().unwrap_or_default();
                    let target = String::from_utf8_lossy(target).into_owned();
                    blob.symbols.insert(name.to_string(), target);
                }
            }
            FdtEvent::EndNode { depth } => {
                tabs(out, depth);
                out.push_str("};\n");
                paths.pop();
            }
        }
    }
    blob.doc = source::parse(&blob.text);
    if let Some((row, e)) = blob.doc.errors.first() {
        anyhow::bail!(
            "cannot read the devicetree blob's source, line {}: {e}",
            row + 1
        );
    }
    Ok(blob)
}

/// The properties dtc's checks read as phandles followed by arguments, with the provider
/// property that counts the arguments (scripts/dtc/checks.c, `WARNING_PROPERTY_PHANDLE_CELLS`);
/// `msi-parent` may leave it out for none.
const SPECIFIERS: [(&str, &str); 16] = [
    ("clocks", "#clock-cells"),
    ("cooling-device", "#cooling-cells"),
    ("dmas", "#dma-cells"),
    ("hwlocks", "#hwlock-cells"),
    ("interrupts-extended", "#interrupt-cells"),
    ("io-channels", "#io-channel-cells"),
    ("iommus", "#iommu-cells"),
    ("mboxes", "#mbox-cells"),
    ("msi-parent", "#msi-cells"),
    ("mux-controls", "#mux-control-cells"),
    ("phys", "#phy-cells"),
    ("power-domains", "#power-domain-cells"),
    ("pwms", "#pwm-cells"),
    ("resets", "#reset-cells"),
    ("sound-dai", "#sound-dai-cells"),
    ("thermal-sensors", "#thermal-sensor-cells"),
];

/// How the cells of a property hold phandles.
enum Shape {
    /// Phandle and arguments, as many as the provider's property names, repeated; `optional` when
    /// a provider without it takes none; `lone` when, without it, a value of one phandle alone
    /// is still sure.
    Specifiers {
        count: String,
        optional: bool,
        lone: bool,
    },
    /// Phandles alone, any number.
    Phandles,
    /// One phandle.
    One,
    /// `interrupt-map`: child unit and interrupt, phandle, parent unit and interrupt.
    Map,
}

/// One cell as written back: a number, or a reference to the node at a path.
enum Item {
    Num(u32),
    Ref(String),
}

/// How a property of `node` holds phandles: by dtc's checks, which also read `interrupt-parent`,
/// `remote-endpoint`, `interrupt-map` and the GPIO properties outside a hog, by the kernel's
/// `*-supply` and `pinctrl-N`, else by the type its binding gives it.
fn shape(node: &Node, name: &str, kind: Option<&str>) -> Option<Shape> {
    let specifiers = |count: &str, optional| Shape::Specifiers {
        count: count.into(),
        optional,
        lone: false,
    };
    let gpio = !name.ends_with(",nr-gpios")
        && ["-gpios", "-gpio"].iter().any(|s| name.ends_with(s))
        || ["gpios", "gpio"].contains(&name);
    let pinctrl = name
        .strip_prefix("pinctrl-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    Some(match name {
        _ if let Some((_, count)) = SPECIFIERS.iter().find(|(p, _)| *p == name) => {
            specifiers(count, name == "msi-parent")
        }
        _ if gpio && node.prop("gpio-hog").is_none() => specifiers("#gpio-cells", false),
        "interrupt-parent" | "remote-endpoint" => Shape::One,
        "interrupt-map" => Shape::Map,
        _ if name.ends_with("-supply") => Shape::One,
        _ if pinctrl => Shape::Phandles,
        _ => match kind? {
            "phandle" => Shape::One,
            // edtlib's rule for the provider's count: `foo-controllers` by `#foo-controller-cells`.
            "phandle-array" => Shape::Specifiers {
                count: format!(
                    "#{}-cells",
                    binding::space(name, None).as_deref().unwrap_or(name)
                ),
                optional: false,
                lone: true,
            },
            _ => return None,
        },
    })
}

impl Blob {
    /// Write the cells that are phandles as references to their nodes, `&label` or `&{/path}`,
    /// each specifier in its own `<>`, and put on each node its labels: those `__symbols__`
    /// gives, else those of the node at the same path in `build`, the source tree of the same
    /// board, else those the node has, as a live tree's from its build. `bindings` are the
    /// kernel's for the tree, which type further properties. A property whose cells do not all
    /// read as phandles and arguments stays numbers, since a wrong reference is worse than none.
    /// A comment after a row it writes, as in dtc's annotated text, stays.
    pub fn refer(&mut self, build: Option<&Doc>, bindings: Option<&Bindings>) {
        let doc = &self.doc;
        let mut labels: HashMap<&str, Vec<&str>> = HashMap::new();
        for (label, path) in &self.symbols {
            labels.entry(path).or_default().push(label);
        }
        for n in build.iter().flat_map(|b| b.walk()).chain(doc.walk()) {
            if !n.labels.is_empty() && !labels.contains_key(&*n.path) {
                labels.insert(&n.path, n.labels.iter().map(String::as_str).collect());
            }
        }
        let kind = |node: &Node, name: &str| {
            let b = bindings?;
            let parent = node.path.rsplit_once('/').map_or("", |(p, _)| p);
            let parent = doc.find_path(if parent.is_empty() { "/" } else { parent });
            let parent: Vec<&str> = parent.iter().flat_map(|p| p.compatibles()).collect();
            let found = node.compatibles().find_map(|c| b.best(c, &parent))?;
            found.binding.properties.get(name)?.kind.clone()
        };
        // The new text of the rows that change, after their tabs.
        let mut rows: HashMap<usize, String> = HashMap::new();
        let skip = ["/__symbols__", "/__fixups__", "/__local_fixups__"];
        for node in doc.walk() {
            if skip.iter().any(|s| node.path.starts_with(s)) {
                continue;
            }
            let names = labels.get(&*node.path).into_iter().flatten();
            let names: Vec<_> = names.filter(|l| label_like(l)).collect();
            if !names.is_empty() && node.path != "/" {
                let mut line = String::new();
                names.iter().for_each(|l| line.push_str(&format!("{l}: ")));
                line.push_str(&node.name);
                line.push_str(" {");
                rows.insert(node.row, line);
            }
            for p in &node.props {
                let Some(shape) = shape(node, &p.name, kind(node, &p.name).as_deref()) else {
                    continue;
                };
                let Some(groups) = self.split(node, p, &shape) else {
                    continue;
                };
                let name = |path: &str| match labels.get(path).and_then(|l| l.first()) {
                    Some(l) if label_like(l) && path != "/" => format!("&{l}"),
                    _ => format!("&{{{path}}}"),
                };
                let groups: Vec<String> = (groups.iter())
                    .map(|g| {
                        let items = g.iter().map(|i| match i {
                            Item::Num(n) => format!("{n:#04x}"),
                            Item::Ref(path) => name(path),
                        });
                        format!("<{}>", items.collect::<Vec<_>>().join(" "))
                    })
                    .collect();
                rows.insert(p.row, format!("{} = {};", p.name, groups.join(", ")));
            }
        }
        if rows.is_empty() {
            return;
        }
        let mut text = String::with_capacity(self.text.len() * 2);
        for (row, line) in self.text.lines().enumerate() {
            let body = line.trim_start_matches('\t');
            text.push_str(&line[..line.len() - body.len()]);
            text.push_str(rows.get(&row).map_or(body, String::as_str));
            // What follows the row's `{` or `;`, such as dtc's origin comment, stays.
            if rows.contains_key(&row) {
                text.push_str(body.find(['{', ';']).map_or("", |i| &body[i + 1..]));
            }
            text.push('\n');
        }
        let doc = source::parse(&text);
        // Text that does not parse back keeps the tree as read.
        if doc.errors.is_empty() {
            (self.text, self.doc) = (text, doc);
        }
    }

    /// The cells of `p` of `node` split as `shape` reads them, each phandle as the path of its
    /// node; `None` when they do not all read so, or when no cell is a phandle.
    fn split(&self, node: &Node, p: &Property, shape: &Shape) -> Option<Vec<Vec<Item>>> {
        // A blob's cells come in one `<>`, an old dtc's annotated text keeps the source's.
        let cells: Vec<u32> = (p.value.iter())
            .map(|v| match v {
                Piece::Cells { bits: 32, cells } => Some(cells),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .flatten()
            .map(|c| match c {
                Cell::Num(n) => u32::try_from(*n).ok(),
                _ => None,
            })
            .collect::<Option<_>>()?;
        let target = |ph: u32| {
            let path = self.phandles.get(&ph)?;
            Some((path.clone(), self.doc.find_path(path)?))
        };
        let count = |n: &Node, name: &str| usize::try_from(binding::num(n, name)?).ok();
        let nums = |c: &[u32]| c.iter().map(|&n| Item::Num(n)).collect::<Vec<_>>();
        let mut groups = Vec::new();
        let mut i = 0;
        while i < cells.len() {
            let ph = cells[i];
            let mut group = Vec::new();
            match shape {
                Shape::One if cells.len() != 1 => return None,
                Shape::One | Shape::Phandles => {
                    group.push(Item::Ref(target(ph)?.0));
                    i += 1;
                }
                // dtc reads a phandle of 0 or -1 as an entry left empty, with no arguments.
                Shape::Specifiers { .. } if ph == 0 || ph == u32::MAX => {
                    group.push(Item::Num(ph));
                    i += 1;
                }
                Shape::Specifiers {
                    count: name,
                    optional,
                    lone,
                } => {
                    let (path, provider) = target(ph)?;
                    let n = match count(provider, name) {
                        Some(n) => n,
                        // Without the count, later cells may be arguments or phandles.
                        None if *optional || *lone && cells.len() == 1 => 0,
                        None => return None,
                    };
                    let args = cells.get(i + 1..)?.get(..n)?;
                    group.push(Item::Ref(path));
                    group.extend(nums(args));
                    i += 1 + n;
                }
                Shape::Map => {
                    let unit = count(node, "#address-cells").unwrap_or(2);
                    let child = unit.checked_add(count(node, "#interrupt-cells")?)?;
                    let ph = *cells.get(i..)?.get(child)?;
                    let (path, parent) = target(ph)?;
                    let n = (count(parent, "#interrupt-cells")?)
                        .checked_add(count(parent, "#address-cells").unwrap_or(0))?;
                    let args = cells.get(i + child + 1..)?.get(..n)?;
                    group.extend(nums(&cells[i..i + child]));
                    group.push(Item::Ref(path));
                    group.extend(nums(args));
                    i += child + 1 + n;
                }
            }
            groups.push(group);
        }
        let referred = groups.iter().flatten().any(|i| matches!(i, Item::Ref(_)));
        referred.then_some(groups)
    }
}

/// Whether `s` can be written as a label.
fn label_like(s: &str) -> bool {
    let mut b = s.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// The bytes of a string as a source writes it, its escapes read as dtc reads them.
fn unescape(s: &str) -> Vec<u8> {
    let (mut out, mut b) = (Vec::with_capacity(s.len()), s.bytes().peekable());
    while let Some(c) = b.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(e) = b.next() else { break };
        // Up to `max` more digits of base `radix` after `first`.
        let mut digits = |first: u32, radix: u32, max: usize| {
            let mut v = first;
            for _ in 0..max {
                match b.next_if(|d| char::from(*d).is_digit(radix)) {
                    Some(d) => v = v * radix + char::from(d).to_digit(radix).unwrap_or(0),
                    None => break,
                }
            }
            v.to_be_bytes()[3]
        };
        out.push(match e {
            b'a' => 7,
            b'b' => 8,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 11,
            b'f' => 12,
            b'r' => b'\r',
            b'0'..=b'7' => digits(u32::from(e - b'0'), 8, 2),
            b'x' => digits(0, 16, 2),
            _ => e,
        });
    }
    out
}

/// One byte of a value as [`same_value`] compares it: a byte, or byte `k` of a reference to the
/// node at a path.
#[derive(PartialEq)]
enum Byte<'a> {
    Plain(u8),
    Ref(&'a str, usize),
}

/// The bytes of `p` in `doc`; `None` for a value with an expression.
fn bytes<'a>(p: &'a Property, doc: &'a Doc) -> Option<Vec<Byte<'a>>> {
    let path = |r: &'a str| binding::target(doc, r).map_or(r, |n| &*n.path);
    let mut out = Vec::new();
    let plain = |out: &mut Vec<Byte>, b: &[u8]| out.extend(b.iter().map(|&b| Byte::Plain(b)));
    for piece in &p.value {
        match piece {
            Piece::Str(s) => plain(&mut out, &[&unescape(s)[..], &[0]].concat()),
            Piece::Bytes(b) => plain(&mut out, b),
            // A path outside cells, as an alias names its node, is a string in a blob.
            Piece::Ref(r) => plain(&mut out, &[path(r).as_bytes(), &[0]].concat()),
            Piece::Cells { bits, cells } => {
                for c in cells {
                    match c {
                        Cell::Num(n) => {
                            plain(&mut out, &n.to_be_bytes()[8 - usize::from(*bits / 8)..])
                        }
                        Cell::Ref(r) => out.extend((0..4).map(|k| Byte::Ref(path(r), k))),
                        Cell::Expr(_) => return None,
                    }
                }
            }
        }
    }
    Some(out)
}

/// The path of the node in `doc` whose phandle the first four of `bytes` hold.
fn named<'a>(bytes: &[Byte], doc: &'a Doc) -> Option<&'a str> {
    let mut cell = [0; 4];
    for (c, b) in cell.iter_mut().zip(bytes.get(..4)?) {
        let Byte::Plain(b) = b else { return None };
        *c = *b;
    }
    let ph = Some(u64::from(u32::from_be_bytes(cell)));
    let mut nodes = doc.walk();
    let is = |n: &&Node| {
        ["phandle", "linux,phandle"]
            .map(|p| binding::num(n, p))
            .contains(&ph)
    };
    nodes.find(is).map(|n| &*n.path)
}

/// Whether property `a` of tree `x` holds the value `b` of tree `y` does, whatever the grouping
/// and the type dtc guessed: a reference is the same as one to the node at the same path, or
/// as a number that is the phandle of that node in the other tree, where that tree does not
/// know the number is a phandle.
pub fn same_value(a: &Property, x: &Doc, b: &Property, y: &Doc) -> bool {
    let (Some(a), Some(b)) = (bytes(a, x), bytes(b, y)) else {
        return false;
    };
    let mut i = 0;
    while i < a.len().min(b.len()) {
        match (&a[i], &b[i]) {
            (Byte::Ref(p, 0), Byte::Plain(_)) if named(&b[i..], y) == Some(p) => i += 4,
            (Byte::Plain(_), Byte::Ref(q, 0)) if named(&a[i..], x) == Some(q) => i += 4,
            (p, q) if p == q => i += 1,
            _ => return false,
        }
    }
    a.len() == b.len()
}

fn tabs(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n('\t', n));
}

/// ` = <value>;` and a newline, typed as dtc's `guess_value_type` types it: strings when every
/// byte is printable or NUL, the last is NUL and NULs are at most half; else cells when the
/// length is a multiple of four; else bytes. Only `;` for an empty value.
fn value(out: &mut String, v: &[u8]) {
    if v.is_empty() {
        out.push_str(";\n");
        return;
    }
    out.push_str(" =");
    let printable = |b: &u8| matches!(b, 0 | 7..=13 | b' '..=b'~');
    let nuls = v.iter().filter(|&&b| b == 0).count();
    if v.ends_with(&[0]) && v.iter().all(printable) && nuls <= v.len() - nuls {
        for (i, s) in v[..v.len() - 1].split(|&b| b == 0).enumerate() {
            out.push_str(if i == 0 { " \"" } else { ", \"" });
            for &b in s {
                match b {
                    7 => out.push_str("\\a"),
                    8 => out.push_str("\\b"),
                    b'\t' => out.push_str("\\t"),
                    b'\n' => out.push_str("\\n"),
                    11 => out.push_str("\\v"),
                    12 => out.push_str("\\f"),
                    b'\r' => out.push_str("\\r"),
                    b'\\' | b'"' => {
                        out.push('\\');
                        out.push(b.into());
                    }
                    _ => out.push(b.into()),
                }
            }
            out.push('"');
        }
    } else if v.len().is_multiple_of(4) {
        out.push_str(" <");
        for (i, c) in v.as_chunks::<4>().0.iter().enumerate() {
            let sep = if i == 0 { "" } else { " " };
            let _ = write!(out, "{sep}{:#04x}", u32::from_be_bytes(*c));
        }
        out.push('>');
    } else {
        out.push_str(" [");
        for (i, b) in v.iter().enumerate() {
            let sep = if i == 0 { "" } else { " " };
            let _ = write!(out, "{sep}{b:02x}");
        }
        out.push(']');
    }
    out.push_str(";\n");
}

/// The blobs in `tests/fixtures/linux/blob` are built with `dtc -I dts -O dtb` from the sources of
/// the same name in `tests/fixtures` (`zephyr.dtb` with `-@`, `faults.dtb` with `-f`) and from
/// `values.dts` beside them, which holds the values whose type dtc guesses.
#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::*;
    use crate::linux_binding;
    use crate::source::{Cell, Piece, Property};

    const FIXTURES: [&str; 3] = ["zephyr", "conflict", "faults"];

    fn fixture(name: &str) -> Vec<u8> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/blob");
        std::fs::read(dir.join(format!("{name}.dtb"))).unwrap()
    }

    /// The bytes a blob holds for `p` of `doc`: each reference the phandle (in cells) or path
    /// (outside them) of its node in `blob`; `None` for a reference to nothing or an expression.
    fn bytes(p: &Property, doc: &Doc, blob: &Blob) -> Option<Vec<u8>> {
        let path = |r: &str| match r.starts_with('/') {
            true => Some(r.to_string()),
            false => doc.find_label(r).map(|n| n.path.clone()),
        };
        let phandle = |r: &str| {
            let path = path(r)?;
            (blob.phandles.iter()).find_map(|(ph, p)| (*p == path).then_some(u64::from(*ph)))
        };
        let mut out = Vec::new();
        for piece in &p.value {
            match piece {
                Piece::Str(s) => out.extend(unescape(s).into_iter().chain([0])),
                Piece::Bytes(b) => out.extend(b),
                Piece::Ref(r) => out.extend(path(r)?.bytes().chain([0])),
                Piece::Cells { bits, cells } => {
                    for c in cells {
                        let n = match c {
                            Cell::Num(n) => *n,
                            Cell::Ref(r) => phandle(r)?,
                            Cell::Expr(_) => return None,
                        };
                        out.extend(&n.to_be_bytes()[8 - usize::from(*bits / 8)..]);
                    }
                }
            }
        }
        Some(out)
    }

    #[test]
    fn reads_the_tree_its_source_built() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in FIXTURES {
            let src = std::fs::read_to_string(dir.join(format!("{name}.dts"))).unwrap();
            let src = source::parse(&src);
            let blob = read(&fixture(name)).unwrap();
            assert_eq!(blob.doc.errors, [], "{name}");
            assert!(
                blob.doc
                    .walk()
                    .all(|n| n.labels.is_empty() && n.origin.is_none())
            );
            let paths = |d: &Doc| {
                let paths = d.walk().map(|n| n.path.clone());
                paths
                    .filter(|p| !p.starts_with("/__symbols__"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(paths(&blob.doc), paths(&src), "{name}");
            // Only a reference to a missing node, which dtc -f writes empty, is left unchecked.
            let mut unchecked = Vec::new();
            for (s, b) in src.walk().zip(blob.doc.walk()) {
                let added = |p: &&Property| p.name == "phandle" && s.prop("phandle").is_none();
                let props: Vec<_> = b.props.iter().filter(|p| !added(p)).collect();
                let names =
                    |ps: &[&Property]| ps.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
                assert_eq!(names(&props), names(&s.props.iter().collect::<Vec<_>>()));
                for (sp, bp) in s.props.iter().zip(props) {
                    match bytes(sp, &src, &blob) {
                        Some(v) => assert_eq!(
                            bytes(bp, &blob.doc, &blob),
                            Some(v),
                            "{} {}",
                            s.path,
                            sp.name
                        ),
                        None => unchecked.push(format!("{} {}", s.path, sp.name)),
                    }
                }
            }
            let expected: &[&str] = match name {
                "faults" => &["/chosen zephyr,shell-uart"],
                _ => &[],
            };
            assert_eq!(unchecked, expected, "{name}");
        }
    }

    #[test]
    fn phandles_and_symbols() {
        let blob = read(&fixture("zephyr")).unwrap();
        assert_eq!(blob.symbols["uart4"], "/soc/serial@40010000");
        let soc = blob.doc.find_path("/soc").unwrap();
        let value = &soc.prop("interrupt-parent").unwrap().value;
        let [Piece::Cells { cells, .. }] = &value[..] else {
            panic!("{value:?}")
        };
        let [Cell::Num(gic)] = cells[..] else {
            panic!("{cells:?}")
        };
        assert_eq!(
            blob.phandles[&u32::try_from(gic).unwrap()],
            blob.symbols["gic"]
        );
        assert_eq!(blob.symbols["gic"], "/gic@a0021000");
        assert!(read(&fixture("conflict")).unwrap().symbols.is_empty());
        assert_eq!(read(&fixture("values")).unwrap().phandles[&7], "/n");
    }

    #[test]
    fn guesses_types_as_dtc_does() {
        let text = read(&fixture("values")).unwrap().text;
        let props = [
            "p0;",
            r#"p1 = "okay";"#,
            r#"p2 = "a", "b";"#,
            r#"p3 = "ab", "";"#,
            "p4 = [61 00 00];",
            "p5 = [00];",
            "p6 = <0x01>;",
            r#"p7 = "tab\there \"q\" \\";"#,
            "p8 = [01 02 03];",
            "p9 = [61 00 00 62 00];",
            r#"p10 = "\a\b\v\f\r\n";"#,
            "p11 = [ff 00];",
            "p12 = <0x00 0x05>;",
        ];
        let mut expected =
            "/dts-v1/;\n\n/memreserve/\t0x0000000000001000 0x0000000000002000;\n/ {\n".to_string();
        expected.extend(props.map(|p| format!("\t{p}\n")));
        expected.push_str("\n\tn {\n\t\tlinux,phandle = <0x07>;\n\t};\n};\n");
        assert_eq!(text, expected);
    }

    #[test]
    fn malformed_blobs_are_errors() {
        let good = fixture("faults");
        for n in 0..good.len() {
            assert!(read(&good[..n]).is_err(), "cut at {n}");
            // The same cut with a total size that matches, which reaches the later checks.
            let mut cut = good[..n].to_vec();
            if let Some(size) = cut.get_mut(4..8) {
                size.copy_from_slice(&u32::try_from(n).unwrap().to_be_bytes());
            }
            assert!(read(&cut).is_err(), "cut at {n}, size patched");
        }
        // Flipped bits in the header, and in the first and last byte of each word of the
        // structure block (tokens, lengths, name offsets), may read or fail, never panic.
        let word = |at: usize| u32::from_be_bytes(good[at..at + 4].try_into().unwrap()) as usize;
        let (start, size) = (word(8), word(36));
        let header = (0..40).flat_map(|i| [(i, 0x01), (i, 0x80), (i, 0xff)]);
        let words = (start..start + size).step_by(4);
        for (i, mask) in header.chain(words.flat_map(|i| [(i, 0xff), (i + 3, 0xff)])) {
            let mut bad = good.clone();
            bad[i] ^= mask;
            let _ = read(&bad);
        }
    }

    #[test]
    fn padding_after_the_blob_reads() {
        let good = fixture("values");
        let mut padded = good.clone();
        padded.extend([0; 64]);
        assert_eq!(read(&padded).unwrap().text, read(&good).unwrap().text);
    }

    #[test]
    fn source_that_does_not_parse_is_an_error() {
        // `#if` is a valid property name that the grammar reads as a preprocessor line.
        let mut blob = fixture("values");
        let at = blob.windows(4).position(|w| w == b"p10\0").unwrap();
        blob[at..at + 3].copy_from_slice(b"#if");
        let e = read(&blob).unwrap_err().to_string();
        assert!(e.contains("line 15: syntax error near `#if"), "{e}");
    }

    /// `dtc -I dtb -O dts` on `dtb`, without the labels dtc makes from `__symbols__`.
    fn dtc(dtb: &Path) -> Option<String> {
        let out = Command::new("dtc")
            .args(["-q", "-I", "dtb", "-O", "dts"])
            .arg(dtb)
            .output();
        let text = String::from_utf8(out.ok()?.stdout).unwrap();
        let labels = regex::Regex::new(r"(?m)^(\t*)(?:[\w]+: )+").unwrap();
        Some(labels.replace_all(&text, "$1").into_owned())
    }

    /// The fixtures, and the MP135F-DK dtb when there is a kernel build, read as dtc prints them.
    #[test]
    fn prints_what_dtc_prints() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/blob");
        let fixtures = (FIXTURES.iter().chain(&["values"])).map(|n| dir.join(format!("{n}.dtb")));
        let kernel = linux_build().map(|b| b.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb"));
        for dtb in fixtures.chain(kernel.filter(|d| d.is_file())) {
            let Some(expected) = dtc(&dtb) else {
                eprintln!("skipped: no dtc on PATH");
                return;
            };
            let text = read(&std::fs::read(&dtb).unwrap()).unwrap().text;
            assert_eq!(text, expected, "{}", dtb.display());
        }
    }

    /// The kernel build tests read: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`.
    fn linux_build() -> Option<PathBuf> {
        let set = std::env::var_os("DTECTIVE_LINUX_BUILD").filter(|v| !v.is_empty());
        let home =
            || Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"));
        let dir = set
            .map(PathBuf::from)
            .or_else(home)
            .filter(|d| d.join(".config").is_file());
        if dir.is_none() {
            eprintln!("skipped: no kernel build (set DTECTIVE_LINUX_BUILD)");
        }
        dir
    }

    /// Every dtb of the kernel build reads, and as dtc prints it when dtc is on PATH:
    /// `cargo test --release blob::tests::kernel_dtbs -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads every dtb of a kernel build"]
    fn kernel_dtbs() {
        let Some(build) = linux_build() else { return };
        let (mut took, mut read_ok, mut failed) = (std::time::Duration::ZERO, 0, Vec::new());
        let dtbs = walkdir::WalkDir::new(build.join("arch"))
            .into_iter()
            .flatten();
        for dtb in dtbs.filter(|e| e.path().extension().is_some_and(|x| x == "dtb")) {
            let (path, bytes) = (dtb.path(), std::fs::read(dtb.path()).unwrap());
            let start = std::time::Instant::now();
            let blob = read(&bytes);
            took += start.elapsed();
            match blob {
                Ok(b) if dtc(path).is_some_and(|t| t != b.text) => {
                    failed.push(format!("{}: not as dtc prints it", path.display()));
                }
                Ok(_) => read_ok += 1,
                Err(e) => failed.push(format!("{}: {e:#}", path.display())),
            }
        }
        eprintln!("{read_ok} dtbs read in {took:?}");
        assert_eq!(failed, Vec::<String>::new());
        assert!(read_ok > 0);
    }

    /// The cells of `p` one by one, each reference as the path of its node in `doc`; `None` for
    /// a value that is not all 32-bit cells.
    fn flat(p: &Property, doc: &Doc) -> Option<Vec<Result<u64, String>>> {
        let mut out = Vec::new();
        for piece in &p.value {
            let Piece::Cells { bits: 32, cells } = piece else {
                return None;
            };
            for c in cells {
                out.push(match c {
                    Cell::Num(n) => Ok(*n),
                    Cell::Ref(r) if r.starts_with('/') => Err(r.clone()),
                    Cell::Ref(r) => Err(doc.find_label(r).map_or(r.clone(), |n| n.path.clone())),
                    Cell::Expr(_) => return None,
                });
            }
        }
        Some(out)
    }

    /// The references of `blob` checked against those of `source`, the tree it was built from:
    /// how many are the source's, how many the source has that `blob` leaves as numbers, and
    /// those that are wrong: a reference to another node, or a number where the source has a
    /// reference in a property `blob` writes references in, which is a specifier split wrong,
    /// unless dtc's own provider count makes that cell an argument, as OMAP's `mboxes` does.
    fn compare(blob: &Blob, source: &Doc) -> (usize, usize, Vec<String>) {
        let (mut resolved, mut left, mut wrong) = (0, 0, Vec::new());
        for n in blob.doc.walk() {
            let Some(s) = source.find_path(&n.path) else {
                continue;
            };
            for p in &n.props {
                let mine = flat(p, &blob.doc).unwrap_or_default();
                let theirs = s.prop(&p.name).and_then(|q| flat(q, source));
                let theirs = theirs.unwrap_or_default();
                let counted = SPECIFIERS.iter().any(|(q, _)| *q == p.name);
                let referred = mine.iter().any(Result::is_err) && !counted;
                for (at, cell) in mine.iter().enumerate() {
                    match (cell, theirs.get(at)) {
                        (Err(a), Some(Err(b))) if a == b => resolved += 1,
                        (Err(a), b) => wrong.push(format!(
                            "{} {}[{at}] = &{{{a}}}, source {b:?}",
                            n.path, p.name
                        )),
                        (Ok(v), Some(Err(b))) if referred => wrong.push(format!(
                            "{} {}[{at}] = {v:#x}, source &{{{b}}}",
                            n.path, p.name
                        )),
                        (Ok(_), Some(Err(_))) => left += 1,
                        _ => {}
                    }
                }
            }
        }
        (resolved, left, wrong)
    }

    /// A blob with `__symbols__` takes its labels from them, and one without from the source
    /// tree given; either way every reference written is the one its source holds.
    #[test]
    fn references_are_the_sources() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for (name, build) in [("zephyr", false), ("conflict", true)] {
            let src = std::fs::read_to_string(dir.join(format!("{name}.dts"))).unwrap();
            let src = source::parse(&src);
            let mut blob = read(&fixture(name)).unwrap();
            blob.refer(build.then_some(&src), None);
            let (resolved, left, wrong) = compare(&blob, &src);
            assert_eq!(wrong, Vec::<String>::new(), "{name}");
            assert!(
                resolved > 0 && blob.doc.find_label("gpioa").is_some(),
                "{name}"
            );
            // Left as numbers: only properties outside dtc's set, such as Zephyr's `pinctrl-N`
            // children and its own phandle-arrays.
            eprintln!("{name}: {resolved} resolved, {left} left");
        }
        let mut blob = read(&fixture("conflict")).unwrap();
        blob.refer(None, None);
        assert!(blob.doc.find_label("gpioa").is_none());
        assert!(
            blob.text
                .contains("interrupt-parent = <&{/soc/interrupt-controller@a0021000}>;"),
            "{}",
            blob.text
        );
    }

    /// Which cells become references, by dtc's property names, by the kernel's bindings, and
    /// which stay numbers: a provider without the count, a phandle of 0, a phandle to nothing,
    /// a property no rule names, and a GPIO hog's `gpios`.
    #[test]
    fn which_cells_are_phandles() {
        let kernel = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/blob-refer-{}", std::process::id()));
        let yaml = kernel.join("Documentation/devicetree/bindings/misc/acme,widget.yaml");
        std::fs::create_dir_all(yaml.parent().unwrap()).unwrap();
        let types = "$ref: /schemas/types.yaml#/definitions";
        std::fs::write(
            &yaml,
            format!(
                "%YAML 1.2\n---\ntitle: Acme widget\nproperties:\n  compatible:\n    \
                 const: acme,widget\n  acme,syscon:\n    {types}/phandle-array\n  acme,peer:\n    \
                 {types}/phandle\n  acme,lone:\n    {types}/phandle-array\n  acme,peers:\n    \
                 {types}/phandle-array\n  access-controllers:\n    {types}/phandle-array\n"
            ),
        )
        .unwrap();
        let lines = |kernel: Option<&Path>| {
            let mut blob = read(&fixture("phandles")).unwrap();
            let all: Vec<&str> = blob.doc.walk().flat_map(Node::compatibles).collect();
            let bindings = kernel.map(|k| linux_binding::scan(k, &all));
            blob.refer(None, bindings.as_ref());
            let dev = blob.doc.find_path("/dev").unwrap();
            let mut out: Vec<String> = (dev.props.iter().skip(1))
                .map(|p| format!("{} = {}", p.name, p.raw))
                .collect();
            for path in ["/pci", "/gpio/hog"] {
                let p = &blob.doc.find_path(path).unwrap().props;
                out.extend(
                    p.iter()
                        .filter(|p| p.name.contains("gpios") || p.name.contains("-map"))
                        .map(|p| p.raw.clone()),
                );
            }
            assert_eq!(blob.doc.find_label("clk0").unwrap().path, "/clk0");
            out
        };
        // Without its provider's count, a phandle-array is sure only when it is one phandle.
        let typed = [
            "acme,syscon = <0x08 0x04 0x08>",
            "acme,peer = <&clk0>",
            "acme,lone = <&syscon>",
            "acme,peers = <0x03 0x08>",
            "access-controllers = <&ctl 0x07>",
        ];
        let untyped = [
            "acme,syscon = <0x08 0x04 0x08>",
            "acme,peer = <0x03>",
            "acme,lone = <0x08>",
            "acme,peers = <0x03 0x08>",
            "access-controllers = <0x09 0x07>",
        ];
        for (kernel, three) in [(None, untyped), (Some(kernel.as_path()), typed)] {
            let mut expected = vec![
                "interrupt-parent = <&intc>",
                "clocks = <&clk 0x03>, <&clk0>, <&clk 0x04>",
                "resets = <0x02 0x01>",
                "dmas = <0x00>",
                "reset-gpios = <&gpio 0x01 0x00>, <0x00>, <&gpio 0x02 0x01>",
                "vdd-supply = <&reg>",
                "pinctrl-0 = <&pins>, <&pins>",
                "msi-parent = <&msi>",
            ];
            expected.extend(three);
            expected.extend([
                "other = <0x02>",
                "power-domains = <0x63>",
                "<0x00 0x00 0x00 0x01 &intc 0x05 0x04>, <0x00 0x00 0x00 0x02 &intc 0x06 0x04>",
                "<0x03 0x00>",
            ]);
            assert_eq!(lines(kernel), expected);
        }
        std::fs::remove_dir_all(&kernel).unwrap();
    }

    /// Values compare as the bytes a blob holds, strings with their escapes read, and a reference
    /// against a number by the node that number names in its own tree.
    #[test]
    fn same_values() {
        let x = source::parse(
            r#"/ { a: n { phandle = <5>; }; o { phandle = <7>; };
               m { s = <0x3d0900>; t = "\t=", "x\101\x42"; q = <&a 1>; r = <5 1>; u = <&a>; }; };"#,
        );
        let y = source::parse(
            r#"/ { n { phandle = <7>; }; o { phandle = <5>; };
               m { s = "", "=\t"; t = [09 3d 00 78 41 42 00]; q = <7 1>; r = <&{/n} 1>; u = <5>; }; };"#,
        );
        let (a, b) = (x.find_path("/m").unwrap(), y.find_path("/m").unwrap());
        let same = |p: &str| same_value(a.prop(p).unwrap(), &x, b.prop(p).unwrap(), &y);
        assert!(["s", "t", "q", "r"].iter().all(|p| same(p)));
        // `u` names /n on one side and /o on the other, though both write 5.
        assert!(!same("u"));
    }

    /// Every reference [`Blob::refer`] writes in each dtb of the kernel build is the one the
    /// dtb's source holds, read from dtc's annotated text of it, with and without the kernel's
    /// bindings; counts what it resolves and what it leaves as numbers:
    /// `cargo test --release blob::tests::kernel_references -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads every dtb of a kernel build twice and runs dtc on each"]
    fn kernel_references() {
        let Some(build) = linux_build() else { return };
        let k = crate::kernel::at(&build).unwrap();
        let (mut dtbs, mut resolved, mut left, mut wrong) = (0, [0; 2], [0; 2], Vec::new());
        let mut no_refs = 0;
        for dtb in crate::kernel::dtbs(&k) {
            let Ok(text) = crate::dtc::annotated(&dtb, &k.dir, &k.source) else {
                continue;
            };
            let source = crate::dtc::read(&text, &k.dir);
            // dtc before 1.7 prints phandles as numbers, so its text cannot tell a reference.
            let refs = |p: &Property| {
                flat(p, &source)
                    .unwrap_or_default()
                    .iter()
                    .any(Result::is_err)
            };
            if !source.walk().any(|n| n.props.iter().any(refs)) {
                no_refs += 1;
                continue;
            }
            let bytes = std::fs::read(&dtb).unwrap();
            dtbs += 1;
            let all: Vec<&str> = source.walk().flat_map(Node::compatibles).collect();
            let bindings = linux_binding::scan(&k.source, &all);
            for (i, bindings) in [None, Some(&bindings)].into_iter().enumerate() {
                let mut blob = read(&bytes).unwrap();
                blob.refer(None, bindings);
                let (r, l, w) = compare(&blob, &source);
                (resolved[i], left[i]) = (resolved[i] + r, left[i] + l);
                wrong.extend(w.into_iter().map(|w| format!("{}: {w}", dtb.display())));
            }
        }
        eprintln!("{no_refs} dtbs skipped: their annotated text has no references");
        eprintln!(
            "{dtbs} dtbs; dtc's names only: {} references resolved, {} left as numbers; \
             with bindings: {} resolved, {} left; {} wrong",
            resolved[0],
            left[0],
            resolved[1],
            left[1],
            wrong.len()
        );
        assert!(dtbs + no_refs > 0);
        assert_eq!(wrong, Vec::<String>::new());
    }
}
