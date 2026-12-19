//! Devicetree source model: parse, outline, labels, origin lines, colour spans, build layers.
//!
//! The types below are the contract other modules code against. Rows and columns are 0-based;
//! span columns count chars, `col` and `end_col` bytes.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tree_sitter::{Node as TsNode, Parser, TreeCursor};

/// A parsed devicetree source file (merged `zephyr.dts`, a `.dts`, `.dtsi` or `.overlay`).
#[derive(Debug, Default, Clone)]
pub struct Doc {
    /// Top-level blocks in file order: `/ { }` and `&label { }` blocks.
    pub nodes: Vec<Node>,
    /// Syntax errors as (row, message).
    pub errors: Vec<(usize, String)>,
    /// Colour spans, sorted by row then start column.
    pub spans: Vec<Span>,
    /// Top-level `/delete-node/ &label;` and `/delete-node/ &{/path};`, with their rows.
    pub deleted_nodes: Vec<(usize, String)>,
    /// The child indices of the first node with each label and of the first with each path, made
    /// on the first lookup.
    pub(crate) lookup: OnceLock<Lookup>,
}

/// Child indices from the top by label, then by path.
type Lookup = (HashMap<String, Vec<usize>>, HashMap<String, Vec<usize>>);

#[derive(Debug, Default, Clone)]
pub struct Node {
    /// Name with unit address, e.g. `serial@40010000`; `/` for the root; `&uart4` for a reference block.
    pub name: String,
    /// Full path, e.g. `/soc/serial@40010000`; for a reference block the reference, e.g. `&uart4`.
    pub path: String,
    pub labels: Vec<String>,
    pub props: Vec<Property>,
    /// Properties a `/delete-property/` in this block removes, in order.
    pub deleted: Vec<String>,
    /// Nodes a `/delete-node/` in this block removes, with their rows: a child's name, or a
    /// `&label` or `&{/path}`.
    pub deleted_nodes: Vec<(usize, String)>,
    pub children: Vec<Node>,
    pub row: usize,
    pub end_row: usize,
    /// Just past the closing `};` on `end_row`.
    pub end_col: usize,
    /// From a `/* node '/x' defined in file:line */` comment, or dtc's after the `{`, when present.
    pub origin: Option<Origin>,
}

#[derive(Debug, Default, Clone)]
pub struct Property {
    pub name: String,
    /// Empty for a boolean property.
    pub value: Vec<Piece>,
    /// The value as written, without the name, `=` and `;`.
    pub raw: String,
    /// Where the name starts (after any label).
    pub row: usize,
    pub col: usize,
    /// Just past the `;` on `end_row`.
    pub end_row: usize,
    pub end_col: usize,
    /// From a `/* in file:line */` comment, or dtc's after the `;`, when present.
    pub origin: Option<Origin>,
}

/// One comma-separated part of a property value.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    /// `<...>`, with `/bits/ n` when given (default 32).
    Cells { bits: u8, cells: Vec<Cell> },
    /// The text between the quotes, escapes as written.
    Str(String),
    /// `[00 11 22]`
    Bytes(Vec<u8>),
    /// A bare `&label` or `&{/path}` outside cells, stored like [`Cell::Ref`].
    Ref(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Num(u64),
    /// `&label` or `&{/path}`, stored as the bare label or path (no `&`, no braces).
    Ref(String),
    /// An expression or macro left as written, e.g. `(1 << 3)` or `GPIO_ACTIVE_LOW`.
    Expr(String),
}

/// A file and 1-based line, path as written in the origin comment (relative to the west workspace),
/// or for dtc's annotated output, as [`crate::dtc::read`] resolves it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Origin {
    pub file: PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub row: usize,
    pub start: usize,
    pub end: usize,
    pub class: Class,
}

/// Syntax classes; the config file names colours by these (lowercase).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    Comment,
    Directive,
    Node,
    Label,
    Property,
    String,
    Number,
    Reference,
    Punctuation,
    Error,
}

impl Doc {
    /// The node carrying `label`, searching every block.
    pub fn find_label(&self, label: &str) -> Option<&Node> {
        self.chain(self.lookup().0.get(label)?).pop()
    }

    /// The labels and paths of every node, first one in [`Doc::walk`] order kept.
    fn lookup(&self) -> &Lookup {
        self.lookup.get_or_init(|| {
            let (mut labels, mut paths) = (HashMap::new(), HashMap::new());
            let mut stack: Vec<(Vec<usize>, &Node)> = self
                .nodes
                .iter()
                .enumerate()
                .rev()
                .map(|(i, n)| (vec![i], n))
                .collect();
            while let Some((at, n)) = stack.pop() {
                for l in &n.labels {
                    labels.entry(l.clone()).or_insert_with(|| at.clone());
                }
                paths.entry(n.path.clone()).or_insert_with(|| at.clone());
                let children = n.children.iter().enumerate().rev();
                stack.extend(children.map(|(i, c)| ([&at[..], &[i]].concat(), c)));
            }
            (labels, paths)
        })
    }

    /// Every node, depth first in file order.
    pub fn walk(&self) -> impl Iterator<Item = &Node> {
        let mut stack: Vec<&Node> = self.nodes.iter().rev().collect();
        std::iter::from_fn(move || {
            let n = stack.pop()?;
            stack.extend(n.children.iter().rev());
            Some(n)
        })
    }

    /// The deepest node whose block covers `row`.
    pub fn node_at(&self, row: usize) -> Option<&Node> {
        self.chain(&self.path_at(row)).pop()
    }

    /// Child indices from the top down to the deepest node covering `row`.
    pub fn path_at(&self, row: usize) -> Vec<usize> {
        let (mut out, mut level) = (Vec::new(), &self.nodes);
        while let Some(i) = level.iter().position(|n| n.row <= row && row <= n.end_row) {
            out.push(i);
            level = &level[i].children;
        }
        out
    }

    /// The nodes along `path` (child indices from the top).
    pub fn chain(&self, path: &[usize]) -> Vec<&Node> {
        let (mut out, mut level) = (Vec::new(), &self.nodes);
        for &i in path {
            let Some(n) = level.get(i) else { break };
            out.push(n);
            level = &n.children;
        }
        out
    }

    /// The node a `&label { }` block of this document stands for; any other node itself.
    pub fn resolve<'a>(&'a self, node: &'a Node) -> &'a Node {
        let label = node.path.strip_prefix('&');
        label.and_then(|l| self.find_label(l)).unwrap_or(node)
    }

    /// The node with this full path; a reference block is found by its reference, e.g. `&uart4`.
    pub fn find_path(&self, path: &str) -> Option<&Node> {
        self.chain(self.lookup().1.get(path)?).pop()
    }

    /// The paths of the nodes that `old` lacks or whose properties differ there.
    pub fn changed(&self, old: &Doc) -> HashSet<String> {
        fn props(n: &Node) -> Vec<(&str, &str)> {
            n.props.iter().map(|p| (&*p.name, &*p.raw)).collect()
        }
        let before: HashMap<_, _> = old.walk().map(|n| (&*n.path, props(n))).collect();
        let differs = |n: &&Node| before.get(&*n.path) != Some(&props(n));
        self.walk()
            .filter(differs)
            .map(|n| n.path.clone())
            .collect()
    }

    /// The origin of what `row` holds: the property covering it, else the deepest node.
    pub fn origin_at(&self, row: usize) -> Option<&Origin> {
        let node = self.node_at(row)?;
        let prop = node.props.iter().find(|p| p.row <= row && row <= p.end_row);
        prop.and_then(|p| p.origin.as_ref())
            .or(node.origin.as_ref())
    }
}

impl Node {
    pub fn prop(&self, name: &str) -> Option<&Property> {
        self.props.iter().find(|p| p.name == name)
    }

    pub fn compatibles(&self) -> impl Iterator<Item = &str> {
        self.prop("compatible").into_iter().flat_map(Property::strs)
    }

    /// The `status` value, `okay` when there is none (edtlib's `Node.status`).
    pub fn status(&self) -> &str {
        self.prop("status")
            .and_then(|p| p.strs().next())
            .unwrap_or("okay")
    }

    pub fn okay(&self) -> bool {
        okay(Some(self.status()))
    }

    /// The node as an overlay refers to it: `&label`, else `&{/path}`.
    pub fn reference(&self) -> String {
        match self.labels.first() {
            Some(l) => format!("&{l}"),
            None => format!("&{{{}}}", self.path),
        }
    }
}

/// Whether a `status` value (none counts as okay) makes a device, as in Zephyr.
pub fn okay(status: Option<&str>) -> bool {
    status.is_none_or(|s| s == "okay" || s == "ok")
}

impl Property {
    pub fn strs(&self) -> impl Iterator<Item = &str> {
        self.value.iter().filter_map(|p| match p {
            Piece::Str(s) => Some(s.as_str()),
            _ => None,
        })
    }

    /// The labels and paths the value references, in order, repeats kept.
    pub fn refs(&self) -> Vec<&str> {
        let mut out = Vec::new();
        for piece in &self.value {
            match piece {
                Piece::Ref(r) => out.push(r.as_str()),
                Piece::Cells { cells, .. } => out.extend(cells.iter().filter_map(|c| match c {
                    Cell::Ref(r) => Some(r.as_str()),
                    _ => None,
                })),
                _ => {}
            }
        }
        out
    }
}

/// Parse devicetree source. Never fails: syntax errors land in [`Doc::errors`].
pub fn parse(src: &str) -> Doc {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_devicetree::LANGUAGE.into())
        .expect("the bundled grammar matches the tree-sitter version");
    // The grammar has no character literals, `&{label/path}` references, `0X` nor C number
    // suffixes; parse with each one as an identifier, `&label`, `0x` or spaces of the same
    // length, so every byte offset still points into `src`, which all text is taken from.
    let tree = parser
        .parse(mask(src).as_bytes(), None)
        .expect("no timeout or cancellation is set");
    let root = tree.root_node();

    let mut top = Node::default();
    fill(&mut top, root, src, &mut None);
    let mut doc = Doc {
        nodes: top.children,
        deleted_nodes: top.deleted_nodes,
        ..Doc::default()
    };
    errors(root, src, &mut doc.errors);
    // Each line with whether it is ASCII, where columns in chars are the byte columns.
    let lines: Vec<(&str, bool)> = src.split('\n').map(|l| (l, l.is_ascii())).collect();
    colour(&mut root.walk(), "", &lines, &mut doc.spans);
    doc.spans.sort_by_key(|s| (s.row, s.start));
    doc
}

/// `src` with every character literal outside strings and comments, e.g. `'D'` or `'\n'`, made
/// underscores, and in each `&{label/path}` reference what follows the `&` too; in a number such
/// as `0X10UL`, the `X` made lower case and a suffix dtc takes (`U`, `L`, `UL`, `LL` or `ULL`)
/// made spaces.
fn mask(src: &str) -> Cow<'_, str> {
    let number = |w: &[u8]| w[0].is_ascii_digit() && b"ULX".contains(&w[1]);
    if !src.contains('\'') && !src.contains("&{") && !src.as_bytes().windows(2).any(number) {
        return Cow::Borrowed(src);
    }
    let mut b = src.as_bytes().to_vec();
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        let skip = if rest.starts_with(b"//") {
            rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            rest.windows(2)
                .position(|w| w == b"*/")
                .map_or(rest.len(), |e| e + 2)
        } else if rest[0] == b'"' {
            let mut j = 1;
            while j < rest.len() && !matches!(rest[j], b'"' | b'\n') {
                j += if rest[j] == b'\\' { 2 } else { 1 };
            }
            j + 1
        } else if rest[0] == b'\'' {
            // One char (UTF-8 bytes up to the next char start) or one escape, then the quote.
            let body = match rest.get(1) {
                Some(b'\\') => 2,
                Some(_) => 1 + rest[2..].iter().take_while(|&&c| c & 0xc0 == 0x80).count(),
                None => 0,
            };
            if body > 0 && rest.get(1 + body) == Some(&b'\'') {
                b[i..i + body + 2].fill(b'_');
            }
            body + 2
        } else if rest.starts_with(b"&{") && rest.get(2) != Some(&b'/') {
            let path = |c: &u8| c.is_ascii_alphanumeric() || b",._+@/-".contains(c);
            let end = 2 + rest[2..].iter().take_while(|c| path(c)).count();
            if rest.get(end) == Some(&b'}') {
                b[i + 1..=i + end].iter_mut().for_each(|c| {
                    if !c.is_ascii_alphanumeric() {
                        *c = b'_';
                    }
                });
            }
            end
        } else if rest[0].is_ascii_digit() && !b[..i].last().is_some_and(|&c| name(c)) {
            let len = rest.iter().take_while(|&&c| name(c)).count();
            let digits = (rest[..len].iter())
                .rposition(|c| !b"UL".contains(c))
                .map_or(0, |d| d + 1);
            let hex = rest.starts_with(b"0X") || rest.starts_with(b"0x");
            let body = rest
                .get(if hex { 2 } else { 0 }..digits)
                .unwrap_or_default();
            let digit = |c: &u8| c.is_ascii_digit() || hex && c.is_ascii_hexdigit();
            let suffix = matches!(
                &rest[digits..len],
                b"" | b"U" | b"L" | b"UL" | b"LL" | b"ULL"
            );
            if suffix && !body.is_empty() && body.iter().all(digit) {
                b[i + digits..i + len].fill(b' ');
                if hex {
                    b[i + 1] = b'x';
                }
            }
            len
        } else {
            1
        };
        i += skip.max(1);
    }
    Cow::Owned(String::from_utf8(b).expect("only whole UTF-8 sequences became ASCII"))
}

/// A byte that may stand in a name, a label or a number.
fn name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b",._+?#@-".contains(&c)
}

/// `s` with whitespace runs as one space.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The devicetree as the build put it together before dtc merged it: `zephyr.dts.pre`, the C
/// preprocessor's output, parsed, with the file and line each of its rows came from. It holds every
/// block of every file in build order, the values a later file overwrites included.
#[derive(Debug, Default)]
pub struct Built {
    pub doc: Doc,
    /// From the line markers: the first row of a stretch, its file and the line of that row.
    marks: Vec<(usize, PathBuf, usize)>,
}

/// One block that writes a node: its file, the 1-based line it opens on, the properties it
/// sets, in order, each with its own file and line as origin, and those it deletes.
#[derive(Debug, Clone)]
pub struct Layer {
    pub file: PathBuf,
    pub line: usize,
    pub props: Vec<Property>,
    pub deleted: Vec<String>,
}

impl Built {
    /// `text` read with its `# <line> "<file>"` markers; a text without them is all `file`.
    pub fn new(text: &str, file: &Path) -> Self {
        let mut marks = vec![(0, file.to_path_buf(), 1)];
        let lines = text.lines().enumerate().map(|(r, l)| match marker(l) {
            Some((line, f)) => {
                marks.push((r + 1, PathBuf::from(f), line));
                ""
            }
            None => l,
        });
        let text = lines.collect::<Vec<_>>().join("\n");
        Built {
            doc: parse(&text),
            marks,
        }
    }

    /// The file and 1-based line of row `row`.
    pub fn at(&self, row: usize) -> Origin {
        let i = self.marks.partition_point(|m| m.0 <= row).saturating_sub(1);
        let (first, file, line) = &self.marks[i];
        Origin {
            file: file.clone(),
            line: line + row - first,
        }
    }

    /// The files the build read, each once, in the order it first read them; not the
    /// preprocessor's own, such as `<built-in>`, nor the file named for the rows before the first
    /// line marker.
    pub fn files(&self) -> Vec<&Path> {
        let marks = &self.marks[(self.marks.len() > 1).into()..];
        let mut out: Vec<&Path> = Vec::new();
        for (_, f, _) in marks {
            if !f.to_string_lossy().starts_with('<') && !out.contains(&f.as_path()) {
                out.push(f);
            }
        }
        out
    }

    /// The rows that came from 1-based `line` of `file`, as the line markers name it.
    pub fn rows<'a>(&'a self, file: &'a Path, line: usize) -> impl Iterator<Item = usize> + 'a {
        let ends = (self.marks.iter().skip(1)).map(|m| m.0).chain([usize::MAX]);
        let stretches = self.marks.iter().zip(ends);
        stretches.filter_map(move |((first, f, at), end)| {
            let row = first + line.checked_sub(*at)?;
            (f == file && row < end).then_some(row)
        })
    }

    /// The blocks that write the node at `path` of the merged tree `merged`, in build order: the
    /// first, which defines it, and every later one that sets or deletes a property.
    pub fn layers(&self, merged: &Doc, path: &str) -> Vec<Layer> {
        let mut out = Vec::new();
        // Each label's nodes at this point of the build, by path, in the order the blocks give it.
        let mut labels: HashMap<&str, Vec<String>> = HashMap::new();
        // The path a `&label`, `&{/path}` or `&{label/path}` names: a label stands for the first
        // node that has it at this point, as dtc resolves it, not one that takes the label after
        // a deletion.
        let resolve = |r: &str, labels: &HashMap<&str, Vec<String>>| {
            let r = r.strip_prefix('&')?.trim_matches(['{', '}']);
            if r.starts_with('/') {
                return Some(r.to_string());
            }
            let (l, rest) = r.split_once('/').unwrap_or((r, ""));
            let node = (labels.get(l).and_then(|p| p.first()).cloned())
                .or_else(|| merged.find_label(l).map(|n| n.path.clone()))?;
            Some(match rest {
                "" => node,
                _ => format!("{node}/{rest}").replace("//", "/"),
            })
        };
        // A deletion of the node or a node above it drops the blocks before it, and the labels
        // of the nodes it deletes.
        let delete = |out: &mut Vec<Layer>, labels: &mut HashMap<_, Vec<String>>, gone| {
            let Some(g): Option<String> = gone else {
                return;
            };
            let under = |p: &str| {
                (p.strip_prefix(g.as_str())).is_some_and(|r| r.is_empty() || r.starts_with('/'))
            };
            if under(path) {
                out.clear();
            }
            labels.values_mut().for_each(|p| p.retain(|p| !under(p)));
        };
        let mut top_deleted = self.doc.deleted_nodes.iter().peekable();
        for top in &self.doc.nodes {
            while let Some((_, r)) = top_deleted.next_if(|(row, _)| *row < top.row) {
                let gone = resolve(r, &labels);
                delete(&mut out, &mut labels, gone);
            }
            // The path a top block stands for: `/`, or the node its `&label` or `&{/path}` names.
            let base = match top.path.strip_prefix('&') {
                Some(_) => match resolve(&top.path, &labels) {
                    Some(p) => p,
                    None => continue,
                },
                None => top.path.clone(),
            };
            let mut stack = vec![top];
            while let Some(n) = stack.pop() {
                stack.extend(n.children.iter().rev());
                let full = format!("{base}{}", &n.path[top.path.len()..]).replace("//", "/");
                for l in &n.labels {
                    labels.entry(l).or_default().push(full.clone());
                }
                for (_, d) in &n.deleted_nodes {
                    let gone = resolve(d, &labels).unwrap_or_else(|| format!("{full}/{d}"));
                    delete(&mut out, &mut labels, Some(gone.replace("//", "/")));
                }
                let writes = !n.props.is_empty() || !n.deleted.is_empty();
                if full != path || !(out.is_empty() || writes) {
                    continue;
                }
                // dtc drops a `name` property, which must repeat the node's name.
                let named = merged
                    .find_path(path)
                    .is_some_and(|m| m.prop("name").is_some());
                let mut props = n.props.clone();
                props.retain(|p| named || p.name != "name");
                for p in &mut props {
                    p.origin = Some(self.at(p.row));
                }
                let Origin { file, line } = self.at(n.row);
                let deleted = n.deleted.clone();
                out.push(Layer {
                    file,
                    line,
                    props,
                    deleted,
                });
            }
        }
        out
    }
}

fn text<'a>(n: TsNode, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

/// Add the nodes and properties under `ts` to `out`, looking through preprocessor conditionals,
/// `/omit-if-no-ref/` and error recovery. `pending` carries a node origin comment to the next node.
fn fill(out: &mut Node, ts: TsNode, src: &str, pending: &mut Option<Origin>) {
    let mut cursor = ts.walk();
    for child in ts.named_children(&mut cursor) {
        match child.kind() {
            "node" => {
                let mut node = node(child, src, &out.path);
                node.origin = pending.take().or(node.origin);
                out.children.push(node);
            }
            "property" => out.props.push(property(child, src)),
            "delete_property" => {
                let name = child.child_by_field_name("name");
                out.deleted.extend(name.map(|n| text(n, src).to_string()));
            }
            "delete_node" => {
                let name = child
                    .child_by_field_name("name")
                    .map_or("", |n| text(n, src));
                let mut c = child.walk();
                let address = (child.children_by_field_name("address", &mut c))
                    .find(|a| a.kind() == "unit_address");
                let name = match address {
                    Some(a) => format!("{name}@{}", text(a, src)),
                    None => name.to_string(),
                };
                out.deleted_nodes.push((child.start_position().row, name));
            }
            "comment" => match origin_comment(text(child, src)) {
                Some((true, o)) => *pending = Some(o),
                Some((false, o)) => {
                    let row = child.start_position().row;
                    if let Some(p) = out.props.last_mut().filter(|p| p.end_row == row) {
                        p.origin = Some(o);
                    } else if out.row == row && out.origin.is_none() {
                        // dtc's comment after a node's `{`
                        out.origin = Some(o);
                    }
                }
                None => {}
            },
            "ERROR" | "omit_if_no_ref" | "preproc_if" | "preproc_ifdef" | "preproc_elif"
            | "preproc_elifdef" | "preproc_else" => fill(out, child, src, pending),
            _ => {}
        }
    }
}

fn node(ts: TsNode, src: &str, parent: &str) -> Node {
    let mut cursor = ts.walk();
    let mut name = ts
        .child_by_field_name("name")
        .map_or("", |n| text(n, src))
        .to_string();
    let address = ts
        .children_by_field_name("address", &mut cursor)
        .find(|a| a.kind() == "unit_address");
    if let Some(a) = address {
        name = format!("{name}@{}", text(a, src));
    }
    let labels = ts
        .children_by_field_name("label", &mut cursor)
        .map(|l| text(l, src).to_string())
        .collect();
    let path = match parent {
        "" => name.clone(),
        "/" => format!("/{name}"),
        _ => format!("{parent}/{name}"),
    };
    let mut node = Node {
        name,
        path,
        labels,
        row: ts.start_position().row,
        end_row: ts.end_position().row,
        end_col: ts.end_position().column,
        ..Node::default()
    };
    fill(&mut node, ts, src, &mut None);
    node
}

fn property(ts: TsNode, src: &str) -> Property {
    let mut cursor = ts.walk();
    let bits = ts
        .children_by_field_name("bits", &mut cursor)
        .find(|b| b.kind() == "integer_literal")
        .and_then(|b| int(text(b, src)))
        .and_then(|b| u8::try_from(b).ok())
        .unwrap_or(32);
    let parts: Vec<TsNode> = ts.children_by_field_name("value", &mut cursor).collect();
    let first = ts.child_by_field_name("bits").or(parts.first().copied());
    let raw = match (first, parts.last()) {
        (Some(s), Some(e)) => src.get(s.start_byte()..e.end_byte()).unwrap_or(""),
        _ => "",
    };
    // `/bits/` sizes the first array only, as dtc reads it.
    let value = (parts.iter().enumerate())
        .filter_map(|(i, p)| {
            let t = text(*p, src);
            Some(match p.kind() {
                "integer_cells" => Piece::Cells {
                    bits: if i == 0 { bits } else { 32 },
                    cells: cells(*p, src),
                },
                "string_literal" => {
                    let t = t.strip_prefix('"').unwrap_or(t);
                    Piece::Str(t.strip_suffix('"').unwrap_or(t).to_string())
                }
                "byte_string_literal" => Piece::Bytes(bytes(t)),
                "reference" => Piece::Ref(ref_name(t)),
                _ => return None,
            })
        })
        .collect();
    let name = ts.child_by_field_name("name");
    let (start, end) = (name.unwrap_or(ts).start_position(), ts.end_position());
    Property {
        name: name.map_or("", |n| text(n, src)).to_string(),
        value,
        raw: raw.to_string(),
        row: start.row,
        col: start.column,
        end_row: end.row,
        end_col: end.column,
        origin: None,
    }
}

/// The cells of `<...>`; a parenthesised expression becomes one `Expr` as written.
fn cells(ts: TsNode, src: &str) -> Vec<Cell> {
    let mut out = Vec::new();
    let (mut depth, mut open) = (0, 0);
    let mut cursor = ts.walk();
    for c in ts.children(&mut cursor) {
        let t = text(c, src);
        match c.kind() {
            "(" => {
                if depth == 0 {
                    open = c.start_byte();
                }
                depth += 1;
            }
            ")" if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    out.push(Cell::Expr(src[open..c.end_byte()].to_string()));
                }
            }
            _ if depth > 0 || !c.is_named() => {}
            "comment" => {}
            "integer_literal" => {
                out.push(int(t).map_or_else(|| Cell::Expr(t.to_string()), Cell::Num))
            }
            "reference" => out.push(Cell::Ref(ref_name(t))),
            _ => out.push(Cell::Expr(t.to_string())),
        }
    }
    out
}

/// A C integer literal: hex, octal or decimal (the grammar has no `U`/`L` suffixes).
fn int(t: &str) -> Option<u64> {
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else if t.len() > 1 && t.starts_with('0') {
        u64::from_str_radix(&t[1..], 8).ok()
    } else {
        t.parse().ok()
    }
}

fn bytes(t: &str) -> Vec<u8> {
    let hex: String = t
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split_whitespace()
        .collect();
    hex.as_bytes()
        .chunks(2)
        .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect()
}

fn ref_name(t: &str) -> String {
    let t = t.trim_start_matches('&');
    t.strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .unwrap_or(t)
        .to_string()
}

/// A line marker `# <line> "<file>" [flags]`: the line of the next row and its file.
pub fn marker(l: &str) -> Option<(usize, String)> {
    let (n, f) = l.strip_prefix("# ")?.split_once(" \"")?;
    Some((n.parse().ok()?, quoted(f)?))
}

/// The text of a line marker's file name up to its closing quote, without the `\` the
/// preprocessor puts before each `\` and `"`, as in a Windows path.
pub fn quoted(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
    None
}

/// `/* node '/x' defined in file:line */` gives (true, origin), `/* in file:line */` (false, origin).
/// dtc's `-T -T` comment `/* file:line:col-line:col, ... */` gives (false, the first position),
/// where a node was defined.
fn origin_comment(t: &str) -> Option<(bool, Origin)> {
    let body = t.strip_prefix("/*")?.strip_suffix("*/")?.trim();
    let (is_node, at) = match body.strip_prefix("node '") {
        Some(rest) => (true, rest.split_once("' defined in ")?.1),
        None => match body.strip_prefix("in ") {
            Some(at) => (false, at),
            None => (false, dtc_position(body)?),
        },
    };
    let (file, line) = at.rsplit_once(':')?;
    let origin = Origin {
        file: file.into(),
        line: line.parse().ok()?,
    };
    Some((is_node, origin))
}

/// `file:line` of the first position in `file:line:col-line:col, ...`.
fn dtc_position(body: &str) -> Option<&str> {
    let first = body.split(", ").next()?;
    let (at, end) = first.rsplit_once('-')?;
    let (at, col) = at.rsplit_once(':')?;
    let (file, line) = at.rsplit_once(':')?;
    let (end_line, end_col) = end.split_once(':')?;
    let numbers = [col, end_line, end_col].map(str::parse::<usize>);
    let line = line.parse::<usize>().is_ok_and(|n| n > 0);
    (line && !file.is_empty() && numbers.iter().all(Result::is_ok)).then_some(at)
}

fn errors(n: TsNode, src: &str, out: &mut Vec<(usize, String)>) {
    let row = n.start_position().row;
    if n.is_missing() {
        out.push((row, format!("missing `{}`", n.kind())));
        return;
    }
    if n.is_error() {
        let t: String = text(n, src)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(40)
            .collect();
        out.push((row, format!("syntax error near `{t}`")));
    }
    if n.has_error() {
        let mut cursor = n.walk();
        for child in n.children(&mut cursor) {
            errors(child, src, out);
        }
    }
}

/// Push a span per token class; tokens directly inside an error-recovery node are `Error`.
fn colour(c: &mut TreeCursor, parent: &str, lines: &[(&str, bool)], out: &mut Vec<Span>) {
    loop {
        let n = c.node();
        let kind = n.kind();
        // A field lookup walks up through hidden repeat nodes, slow in long cell lists, so only
        // the kinds matched by field below look theirs up.
        let field = match kind {
            "identifier" | "@" | "unit_address" => c.field_name(),
            _ => None,
        };
        let class = match (kind, field) {
            ("comment", _) => Some(Class::Comment),
            _ if parent == "ERROR" && !matches!(kind, "node" | "property" | "ERROR") => {
                Some(Class::Error)
            }
            ("reference", _) => Some(Class::Reference),
            ("string_literal" | "system_lib_string", _) => Some(Class::String),
            ("integer_literal" | "byte_string_literal", _) => Some(Class::Number),
            ("identifier", Some("label")) => Some(Class::Label),
            ("identifier" | "@" | "unit_address", Some("name" | "address"))
                if matches!(parent, "node" | "delete_node") =>
            {
                Some(Class::Node)
            }
            ("identifier", Some("name")) if matches!(parent, "property" | "delete_property") => {
                Some(Class::Property)
            }
            _ if n.is_named() => None,
            ("{" | "}" | ";" | "," | "<" | ">" | "=" | ":" | "(" | ")", _) => {
                Some(Class::Punctuation)
            }
            (k, _) if k.len() > 1 && (k.starts_with('/') || k.starts_with('#')) => {
                Some(Class::Directive)
            }
            _ => None,
        };
        match class {
            Some(class) => push(out, lines, n, class),
            None => {
                if c.goto_first_child() {
                    colour(c, kind, lines, out);
                    c.goto_parent();
                }
            }
        }
        if !c.goto_next_sibling() {
            break;
        }
    }
}

/// Push `n` as one span per row it covers, columns in chars.
fn push(out: &mut Vec<Span>, lines: &[(&str, bool)], n: TsNode, class: Class) {
    let chars = |(line, ascii): (&str, bool), byte: usize| match ascii {
        true => byte,
        false => line.get(..byte).map_or(byte, |s| s.chars().count()),
    };
    let (s, e) = (n.start_position(), n.end_position());
    for row in s.row..=e.row {
        let line = lines.get(row).copied().unwrap_or(("", true));
        let start = if row == s.row {
            chars(line, s.column)
        } else {
            0
        };
        let end = if row == e.row {
            chars(line, e.column)
        } else {
            chars(line, line.0.len())
        };
        if end > start {
            out.push(Span {
                row,
                start,
                end,
                class,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(name: &str) -> String {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        fs::read_to_string(dir.join(name)).unwrap()
    }

    fn row_of(src: &str, needle: &str) -> usize {
        src.lines().position(|l| l.contains(needle)).unwrap()
    }

    fn origin(file: &str, line: usize) -> Option<Origin> {
        Some(Origin {
            file: file.into(),
            line,
        })
    }

    const BOARD: &str = "zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts";
    const SOC: &str = "zephyr/dts/arm/st/mp13/stm32mp13.dtsi";

    #[test]
    fn zephyr_dts_outline() {
        let src = fixture("zephyr.dts");
        let doc = parse(&src);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        assert_eq!(doc.nodes.len(), 1);
        assert_eq!(doc.nodes[0].path, "/");
        assert_eq!(doc.walk().count(), 222);
        assert_eq!(doc.walk().map(|n| n.props.len()).sum::<usize>(), 996);

        let uart4 = doc.find_label("uart4").unwrap();
        assert_eq!(uart4.path, "/soc/serial@40010000");
        assert_eq!(uart4.name, "serial@40010000");
        assert_eq!(
            doc.find_path("/soc/serial@40010000").unwrap().labels,
            ["uart4"]
        );
        assert_eq!(uart4.row, row_of(&src, "uart4: serial@40010000 {"));
        assert_eq!(uart4.end_row, uart4.row + 11);
        let pinctrl_row = row_of(&src, "pinctrl-0 = < &uart4_tx_pd6");
        assert_eq!(doc.node_at(pinctrl_row).unwrap().path, uart4.path);
        assert!(doc.node_at(0).is_none());

        let pinctrl = uart4.prop("pinctrl-0").unwrap();
        let tx_rx = vec![
            Cell::Ref("uart4_tx_pd6".into()),
            Cell::Ref("uart4_rx_pd8".into()),
        ];
        assert_eq!(
            pinctrl.value,
            [Piece::Cells {
                bits: 32,
                cells: tx_rx
            }]
        );
        assert_eq!(pinctrl.raw, "< &uart4_tx_pd6 &uart4_rx_pd8 >");
        assert_eq!(uart4.prop("clocks").unwrap().refs(), ["rcc", "rcc"]);
        let chosen = doc.find_path("/chosen").unwrap();
        assert_eq!(
            chosen.prop("zephyr,console").unwrap().value,
            [Piece::Ref("uart4".into())]
        );

        let clocks = uart4.prop("clocks").unwrap();
        assert_eq!(
            (clocks.row + 1, clocks.end_row),
            (clocks.end_row, clocks.end_row)
        );
        assert_eq!(clocks.value.len(), 2);
        let compatible = &doc
            .find_path("/soc")
            .unwrap()
            .prop("compatible")
            .unwrap()
            .value;
        assert_eq!(compatible.len(), 3);
        assert_eq!(compatible[2], Piece::Str("simple-bus".into()));
        let ranges = doc.find_path("/soc").unwrap().prop("ranges").unwrap();
        assert!(ranges.value.is_empty() && ranges.raw.is_empty());
    }

    /// A changed value, a new property and a new node count; moved rows and comments do not.
    #[test]
    fn changed_nodes() {
        let old = parse("/ { a { x = <1>; }; b { y; }; c { }; };\n");
        let new =
            parse("/* moved */\n/ {\n a { x = <2>; };\n b { y; };\n c { z; };\n d { };\n};\n");
        let mut changed: Vec<_> = new.changed(&old).into_iter().collect();
        changed.sort();
        assert_eq!(changed, ["/a", "/c", "/d"]);
        assert!(old.changed(&old).is_empty());
    }

    #[test]
    fn zephyr_dts_origins() {
        let doc = parse(&fixture("zephyr.dts"));
        assert!(doc.walk().all(|n| n.origin.is_some()));
        assert!(
            doc.walk()
                .flat_map(|n| &n.props)
                .all(|p| p.origin.is_some())
        );
        let uart4 = doc.find_label("uart4").unwrap();
        assert_eq!(uart4.origin, origin(SOC, 253));
        assert_eq!(uart4.prop("compatible").unwrap().origin, origin(SOC, 254));
        // A multi-line value takes the comment after its last line.
        assert_eq!(uart4.prop("clocks").unwrap().origin, origin(SOC, 256));
        assert_eq!(uart4.prop("pinctrl-0").unwrap().origin, origin(BOARD, 164));
        assert_eq!(
            doc.nodes[0].origin,
            origin("zephyr/dts/common/skeleton.dtsi", 9)
        );
    }

    #[test]
    fn dtc_comments_off_the_format_give_no_origin() {
        let at = |c: &str| parse(&format!("/ {{\n\tx; /* {c} */\n}};\n")).nodes[0].props[0].clone();
        assert_eq!(at("f:2:1-2:3, g:4:1-4:2").origin, origin("f", 2));
        for c in [
            ":1:2-3:4",
            "f:0:1-1:1",
            "f:1:1-1:1:1",
            "<no-file>:<no-line>",
        ] {
            assert_eq!(at(c).origin, None, "{c}");
        }
    }

    #[test]
    fn zephyr_dts_spans() {
        let src = fixture("zephyr.dts");
        let doc = parse(&src);
        let lines: Vec<&str> = src.lines().collect();
        for w in doc.spans.windows(2) {
            assert!((w[0].row, w[0].end) <= (w[1].row, w[1].start), "{w:?}");
        }
        for s in &doc.spans {
            assert!(
                s.start < s.end && s.end <= lines[s.row].chars().count(),
                "{s:?}"
            );
            assert_ne!(s.class, Class::Error);
        }
        let row = row_of(&src, "uart4: serial@40010000 {");
        let on_row: Vec<(usize, usize, Class)> = doc
            .spans
            .iter()
            .filter(|s| s.row == row)
            .map(|s| (s.start, s.end, s.class))
            .collect();
        let expect = [
            (2, 7, Class::Label),
            (7, 8, Class::Punctuation),
            (9, 15, Class::Node),
            (15, 16, Class::Node),
            (16, 24, Class::Node),
            (25, 26, Class::Punctuation),
        ];
        assert_eq!(on_row, expect);
        let row = row_of(&src, "current-speed = < 0x1c200 >;");
        let classes: Vec<Class> = doc
            .spans
            .iter()
            .filter(|s| s.row == row)
            .map(|s| s.class)
            .collect();
        use Class::*;
        let expect = [
            Property,
            Punctuation,
            Punctuation,
            Number,
            Punctuation,
            Punctuation,
            Comment,
        ];
        assert_eq!(classes, expect);
        assert_eq!(doc.spans[0].class, Directive);
    }

    /// A label or path given twice finds the first node in walk order, a clone the same.
    #[test]
    fn first_label_and_path_found() {
        let doc = parse("/ { a: x { }; y { a: z { }; }; };\n/ { x { b: w { }; }; };\n").clone();
        assert_eq!(doc.find_label("a").unwrap().path, "/x");
        assert_eq!(doc.find_path("/x").unwrap().row, 0);
        assert_eq!(doc.find_label("b").unwrap().path, "/x/w");
        assert!(doc.find_label("c").is_none() && doc.find_path("/c").is_none());
    }

    #[test]
    fn overlay() {
        let src = fixture("board.overlay");
        let doc = parse(&src);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        let paths: Vec<&str> = doc.nodes.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(paths, ["/", "&usart1", "&i2c1"]);
        assert_eq!(doc.nodes[1].name, "&usart1");
        assert!(doc.find_path("&i2c1/sensor@68").is_some());
        assert_eq!(doc.find_label("green_led").unwrap().path, "/leds/led_0");
        assert_eq!(doc.find_label("leds").unwrap().path, "/leds");
        let gpios = doc.find_label("green_led").unwrap().prop("gpios").unwrap();
        let cells = vec![
            Cell::Ref("gpioa".into()),
            Cell::Num(5),
            Cell::Expr("GPIO_ACTIVE_HIGH".into()),
        ];
        assert_eq!(gpios.value, [Piece::Cells { bits: 32, cells }]);
        assert!(doc.walk().all(|n| !n.name.contains("spi2")));
        assert_eq!(doc.walk().count(), 8);

        let include = row_of(&src, "#include");
        let delete = row_of(&src, "/delete-node/");
        let directive = |row| {
            doc.spans
                .iter()
                .any(|s| s.row == row && s.class == Class::Directive)
        };
        assert!(directive(include) && directive(delete));
        let reg = row_of(&src, "reg = <0x68>");
        assert_eq!(doc.node_at(reg).unwrap().path, "&i2c1/sensor@68");
    }

    #[test]
    fn broken_file() {
        let src = fixture("broken.dts");
        let doc = parse(&src);
        assert!(!doc.errors.is_empty());
        assert!(
            doc.errors
                .iter()
                .any(|(row, _)| *row == row_of(&src, "\"x\""))
        );
        assert!(doc.spans.iter().any(|s| s.class == Class::Error));
        assert!(doc.walk().any(|n| n.name == "broken"));
    }

    #[test]
    fn values() {
        let src = "/ { a: b: n@1 { p = /bits/ 8 <1 0x1f 017>, \"s\", [00 1f], &x;\n\
                   q = <&{/a/b} (1 + (2)) M 2>; }; };";
        let doc = parse(src);
        let n = doc.find_path("/n@1").unwrap();
        assert_eq!(n.labels, ["a", "b"]);
        let p = n.prop("p").unwrap();
        let expect = [
            Piece::Cells {
                bits: 8,
                cells: vec![Cell::Num(1), Cell::Num(31), Cell::Num(15)],
            },
            Piece::Str("s".into()),
            Piece::Bytes(vec![0, 0x1f]),
            Piece::Ref("x".into()),
        ];
        assert_eq!(p.value, expect);
        assert_eq!(p.raw, "/bits/ 8 <1 0x1f 017>, \"s\", [00 1f], &x");
        let cells = vec![
            Cell::Ref("/a/b".into()),
            Cell::Expr("(1 + (2))".into()),
            Cell::Expr("M".into()),
            Cell::Num(2),
        ];
        assert_eq!(
            n.prop("q").unwrap().value,
            [Piece::Cells { bits: 32, cells }]
        );
        assert_eq!(p.refs(), ["x"]);
        assert_eq!(n.prop("q").unwrap().refs(), ["/a/b"]);
    }

    /// Numbers with C suffixes or an upper-case `0X` are one cell each, as the kernel's headers
    /// write them, and `/bits/` sizes only the array it stands before, as dtc reads it.
    #[test]
    fn numbers_as_dtc_reads_them() {
        let src = "/ { n { p = <0x8000U 1 102U 0X06000020 0x10UL (1U << 2)>;\n\
                   q = /bits/ 8 <0x0 0x44>, <0x1 0x6b>; }; };";
        let doc = parse(src);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        let n = doc.find_path("/n").unwrap();
        let cells = [0x8000, 1, 102, 0x0600_0020, 0x10].map(Cell::Num);
        let mut cells = cells.to_vec();
        cells.push(Cell::Expr("(1U << 2)".into()));
        assert_eq!(
            n.prop("p").unwrap().value,
            [Piece::Cells { bits: 32, cells }]
        );
        let q = [(8, 0, 0x44), (32, 1, 0x6b)]
            .map(|(bits, a, b)| Piece::Cells {
                bits,
                cells: vec![Cell::Num(a), Cell::Num(b)],
            })
            .to_vec();
        assert_eq!(n.prop("q").unwrap().value, q);
        // dtc takes no lower-case suffix.
        let doc = parse("/ { n { p = <1u>; }; };");
        let one = [Piece::Cells {
            bits: 32,
            cells: vec![Cell::Num(1)],
        }];
        assert_ne!(doc.find_path("/n").unwrap().prop("p").unwrap().value, one);
    }

    /// Character literals in macro arguments, as Zephyr's pinctrl headers use them, parse; a
    /// quote in a string or a comment stays as it is.
    #[test]
    fn char_literals() {
        let src =
            "/ { n { p = <STM32_PINMUX('D', 6, AF8) '\\n' 1>; s = \"it's\"; }; /* don't */ };\n";
        let doc = parse(src);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        let n = doc.find_path("/n").unwrap();
        let cells = vec![
            Cell::Expr("STM32_PINMUX('D', 6, AF8)".into()),
            Cell::Expr("'\\n'".into()),
            Cell::Num(1),
        ];
        assert_eq!(
            n.prop("p").unwrap().value,
            [Piece::Cells { bits: 32, cells }]
        );
        assert_eq!(n.prop("s").unwrap().value, [Piece::Str("it's".into())]);
    }

    /// Line markers give each row its file and line; a node's layers are its blocks in order,
    /// `&label` ones too, one that only deletes a property as well, a block that only holds
    /// child nodes left out.
    #[test]
    fn layers_in_build_order() {
        let pre = "# 1 \"/b/board.dts\" 1\n/dts-v1/;\n# 1 \"/b/soc.dtsi\" 1\n/ {\n\tsoc {\n\
                   \t\tu: serial@1 {\n\t\t\treg = <1>;\n\t\t\tstatus = \"disabled\";\n\t\t};\n\
                   \t};\n};\n# 3 \"/b/board.dts\" 2\n&u {\n\tstatus = \"okay\";\n};\n\
                   / {\n\tsoc {\n\t\tother {};\n\t};\n};\n# 1 \"/b/app.overlay\" 1\n\
                   &{/soc/serial@1} {\n\tspeed = <9>;\n\tc { x; };\n};\n\
                   &u {\n\t/delete-property/ speed;\n};\n&{u/c} {\n\ty;\n};\n";
        let merged = parse("/ { soc { u: serial@1 { }; }; };");
        let built = Built::new(pre, Path::new("zephyr.dts"));
        assert!(built.doc.errors.is_empty(), "{:?}", built.doc.errors);
        let at = |f: &str, line| Origin {
            file: f.into(),
            line,
        };
        assert_eq!(built.at(0), at("zephyr.dts", 1));
        assert_eq!(built.at(1), at("/b/board.dts", 1));
        assert_eq!(built.at(6), at("/b/soc.dtsi", 4));
        let layers = built.layers(&merged, "/soc/serial@1");
        let seen: Vec<_> = (layers.iter())
            .map(|l| {
                let names: Vec<_> = l.props.iter().map(|p| p.name.as_str()).collect();
                (l.file.to_str().unwrap(), l.line, names)
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("/b/soc.dtsi", 3, vec!["reg", "status"]),
                ("/b/board.dts", 3, vec!["status"]),
                ("/b/app.overlay", 1, vec!["speed"]),
                ("/b/app.overlay", 5, vec![]),
            ]
        );
        assert_eq!(layers[3].deleted, ["speed"]);
        assert_eq!(layers[2].props[0].origin, Some(at("/b/app.overlay", 2)));
        let soc = built.layers(&merged, "/soc");
        assert_eq!(soc.len(), 1, "{soc:#?}");
        // `&{label/path}` names a node below the label's.
        let c = built.layers(&merged, "/soc/serial@1/c");
        assert_eq!(c.iter().map(|l| l.line).collect::<Vec<_>>(), [3, 8]);
        assert_eq!(c[1].props[0].name, "y");
        // A Windows path comes with its backslashes doubled.
        let win = Built::new(
            "# 1 \"C:\\\\zp\\\\a \\\"b\\\".dts\" 1\n/ { };\n",
            Path::new("z.dts"),
        );
        assert_eq!(win.at(1).file, Path::new(r#"C:\zp\a "b".dts"#));
        // Without markers every row is the file's own.
        let alone = Built::new("/ { n { a; }; };\n", Path::new("a.dts"));
        let n = alone.layers(&alone.doc, "/n");
        assert_eq!((n[0].file.to_str(), n[0].line), (Some("a.dts"), 1));
    }

    /// A node deleted and written again starts over: the blocks before the deletion are not its
    /// layers, whether the deletion names it by label or deletes a node above it.
    #[test]
    fn layers_after_delete_node() {
        let board = "# 1 \"/b/board.dts\" 1\n/ {\n flash {\n  partitions {\n   \
                     storage_partition: partition@f8000 {\n    label = \"storage\";\n    \
                     read-only;\n   };\n  };\n };\n};\n# 1 \"/b/app.overlay\" 1\n";
        let again = "/ {\n flash {\n  partitions {\n   partition@f8000 {\n    \
                     label = \"data\";\n   };\n  };\n };\n};\n";
        let merged = parse(again);
        let path = "/flash/partitions/partition@f8000";
        for delete in [
            "/delete-node/ &storage_partition;\n",
            "&{/flash} {\n /delete-node/ partitions;\n};\n",
        ] {
            let built = Built::new(&format!("{board}{delete}{again}"), Path::new("zephyr.dts"));
            assert!(built.doc.errors.is_empty(), "{:?}", built.doc.errors);
            let layers = built.layers(&merged, path);
            let seen: Vec<_> = layers.iter().map(|l| l.file.to_str().unwrap()).collect();
            assert_eq!(seen, ["/b/app.overlay"], "{delete}");
        }
        // A `&label` block before the deletion writes the old node, not the new one that takes
        // the label after it.
        let board = "# 1 \"/b/soc.dtsi\" 1\n/ {\n mem {\n  m: m@1 {\n   reg = <1>;\n  };\n };\n};\n\
                     # 1 \"/b/modem.dtsi\" 1\n&m {\n status = \"okay\";\n};\n\
                     # 1 \"/b/board.dts\" 1\n/ {\n mem {\n  /delete-node/ m@1;\n  \
                     m: m@2 {\n   reg = <2>;\n  };\n };\n};\n";
        let merged = parse("/ { mem { m: m@2 { reg = <2>; }; }; };");
        let built = Built::new(board, Path::new("a.dts"));
        let layers = built.layers(&merged, "/mem/m@2");
        let seen: Vec<_> = layers.iter().map(|l| l.file.to_str().unwrap()).collect();
        assert_eq!(seen, ["/b/board.dts"]);
        // A label two nodes have, one of them deleted before the `&label` block: the block writes
        // the one left.
        let pmics = "/ {\n k: a@1 {\n  reg = <1>;\n };\n p: p {\n  k: a@2 {\n   reg = <2>;\n  };\n \
                     };\n};\n/delete-node/ &p;\n&k {\n x;\n};\n";
        let merged = parse("/ { k: a@1 { reg = <1>; x; }; };");
        let layers = Built::new(pmics, Path::new("a.dts")).layers(&merged, "/a@1");
        let lines: Vec<_> = layers.iter().map(|l| l.line).collect();
        assert_eq!(lines, [2, 12]);
    }

    /// dtc drops a `name` property that repeats the node's name, so it is no layer's write when
    /// the merged tree has none; a tree that keeps it, as Zephyr's does, keeps the write.
    #[test]
    fn layers_without_a_name_property_dtc_dropped() {
        let built = Built::new(
            "/ { memory@0 { name = \"memory\"; reg = <0>; }; };",
            Path::new("a.dts"),
        );
        let names = |merged: &str| {
            let layers = built.layers(&parse(merged), "/memory@0");
            let props = layers[0].props.iter().map(|p| p.name.clone());
            props.collect::<Vec<_>>()
        };
        assert_eq!(names("/ { memory@0 { reg = <0>; }; };"), ["reg"]);
        let kept = "/ { memory@0 { name = \"memory\"; reg = <0>; }; };";
        assert_eq!(names(kept), ["name", "reg"]);
    }

    /// The MP135 build: uart4 from the SoC file, then the board's `&uart4`.
    #[test]
    fn uart4_layers_on_the_mp135_build() {
        let Some((_, build)) = crate::build_in("zephyr/build") else {
            return;
        };
        let dir = build.join("zephyr");
        let (Ok(pre), Ok(dts)) = (
            fs::read_to_string(dir.join("zephyr.dts.pre")),
            fs::read_to_string(dir.join("zephyr.dts")),
        ) else {
            return eprintln!("skipped: no build at {}", dir.display());
        };
        let (merged, built) = (parse(&dts), Built::new(&pre, Path::new("zephyr.dts")));
        let uart4 = merged.find_label("uart4").unwrap();
        let layers = built.layers(&merged, &uart4.path);
        let files: Vec<_> = layers.iter().map(|l| l.file.file_name().unwrap()).collect();
        assert_eq!(
            files,
            ["stm32mp13.dtsi", "stm32mp135f_dk.dts"],
            "{layers:#?}"
        );
        assert_eq!(layers[0].props[0].name, "compatible");
        assert!(layers[1].props.iter().any(|p| p.name == "current-speed"));
    }
}
