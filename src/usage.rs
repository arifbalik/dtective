//! Who uses a node: driver, compiled object references, source and header matches, the linker
//! script, Zephyr's dependency graph, referencing nodes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use object::{Object, ObjectSymbol};

pub use crate::api::refs;
pub(crate) use crate::api::{ident, path_ident};
use crate::source::{Doc, Node};
use crate::tooling::{Run, Tooling};

/// One place that uses a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub file: PathBuf,
    /// 1-based.
    pub line: Option<usize>,
    pub how: How,
}

/// Where a use comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// The file's compiled object defines the node's device `__device_dts_ord_<N>` (exact, `built`);
    /// without one, the file defines `DT_DRV_COMPAT` for one of the node's compatibles and is `built`
    /// when the build compiles it.
    Driver { built: bool },
    /// The compiled object references the node's device symbol `__device_dts_ord_<N>` (exact).
    Object,
    /// The compiled source names the node (text match); holds the matched text, e.g. `DT_CHOSEN(zephyr_console)`.
    Text(String),
    /// Property `prop` of node `node` references this node; `file` is the doc, `line` the property's.
    Node { node: String, prop: String },
    /// A compiled source or a header it includes holds a compatible of the node as a token (text
    /// match); holds the line, e.g. `#define _DT_COMPATIBLE zephyr_memory_region`.
    Compat(String),
    /// `zephyr/linker.cmd` names the node's `zephyr,memory-region` (exact); holds the fragment.
    Linker(String),
    /// A Kconfig line names the node's `DT_HAS` symbol or passes its compatible, label, path, chosen
    /// or alias to a `dt_*` function (exact); holds the line.
    Kconfig(String),
    /// Zephyr's dependency graph (`<node>_REQUIRES_ORDS`): the node depends on this one (exact).
    Requires(String),
    /// Zephyr's dependency graph (`<node>_SUPPORTS_ORDS`): this node depends on the node (exact).
    RequiredBy(String),
    /// A `dt_*` call in a CMake file the build read names the node (exact): the call as
    /// `dt_chosen(… "zephyr,sram")`, the variables the calls after it set from the path it
    /// returned, and whether it ran.
    Cmake {
        call: String,
        outputs: Vec<String>,
        run: Run,
    },
    /// A test scenario's `filter:` names the node in a `dt_*` function (exact).
    Filter { scenario: String, expr: String },
    /// `west flash` with these runners (`--dt-flash=y`) writes at the node's address; `default`
    /// when the default flash runner is one of them (exact).
    Runner {
        runners: Vec<String>,
        default: bool,
        address: u64,
    },
    /// Another image of the sysbuild build has the node at the same path (exact): its name,
    /// whether the node is okay there and the chosen names it has there.
    Image {
        name: String,
        okay: bool,
        chosen: Vec<String>,
    },
}

impl How {
    /// Whether the use is exact, not a text match.
    pub fn exact(&self) -> bool {
        !matches!(self, How::Text(_) | How::Compat(_))
    }
}

impl Use {
    /// The subsystem: the directory of the using file.
    pub fn subsystem(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new(""))
    }
}

/// Build data read once and reused for every node.
#[derive(Debug, Default)]
pub struct Index {
    /// `DT_DRV_COMPAT` value to the files and lines defining it.
    drivers: HashMap<String, Vec<(PathBuf, usize)>>,
    /// Compatible in identifier form, one no file defines `DT_DRV_COMPAT` for, to the compiled
    /// sources CMake adds under a Kconfig symbol that depends on its `DT_HAS` symbol: drivers such as
    /// pin controllers.
    gated: HashMap<String, Vec<PathBuf>>,
    /// Node path to dependency ordinal.
    ords: HashMap<String, u32>,
    /// Dependency ordinal to the compiled sources whose object references `__device_dts_ord_<N>`.
    objects: HashMap<u32, Vec<PathBuf>>,
    /// Dependency ordinal to the compiled sources whose object defines `__device_dts_ord_<N>`.
    devices: HashMap<u32, Vec<PathBuf>>,
    /// Compiled sources and their text.
    sources: Vec<(PathBuf, String)>,
    /// Node path to its [`How::Requires`] and [`How::RequiredBy`] uses.
    graph: HashMap<String, Vec<Use>>,
    /// Node identifier (`DT_N_S_soc_S_serial_40004400`) to the macros the header defines for it.
    defines: HashMap<String, Defines>,
    /// Compatible token (`st_stm32_uart`) to the [`How::Compat`] lines of the compiled sources and
    /// the headers they include.
    compat: HashMap<String, Vec<Use>>,
    /// The build tooling: CMake, the linker script, test filters, the flash runner, other images.
    pub tools: Tooling,
    /// The build stopped before it compiled every source, so a device may be missing only for
    /// that.
    pub partial: bool,
    /// The objects are GCC LTO bitcode (`CONFIG_LTO`), which holds no `__device_dts_ord_<N>`
    /// symbols, so no device or object reference is known.
    pub lto: bool,
}

impl Index {
    /// Reads the build in `build` and the driver sources under `zephyr_base` (`drivers`, `subsys`, `soc`)
    /// and `app`.
    pub fn new(build: &Path, zephyr_base: &Path, app: Option<&Path>) -> Result<Index> {
        let mut index = Index::default();
        for dir in ["drivers", "subsys", "soc"]
            .map(|d| zephyr_base.join(d))
            .iter()
            .map(PathBuf::as_path)
            .chain(app)
        {
            scan_drivers(dir, &mut index.drivers);
        }

        let gen_h = build.join("zephyr/include/generated/zephyr/devicetree_generated.h");
        let header = fs::read_to_string(&gen_h)
            .with_context(|| format!("reading {}", crate::slashed(&gen_h)))?;
        index.ords = ords(&header);
        (index.graph, index.defines) = graph(&header, &index.ords, &gen_h);
        index.tools = Tooling::new(build, app, &header, &index.ords);
        let compats: HashSet<&str> = header
            .lines()
            .filter_map(|l| {
                l.split_once("_COMPAT_MATCHES_")?
                    .1
                    .split_whitespace()
                    .next()
            })
            .collect();

        let db = build.join("compile_commands.json");
        let db: serde_json::Value = serde_json::from_slice(
            &fs::read(&db).with_context(|| format!("reading {}", crate::slashed(&db)))?,
        )
        .with_context(|| format!("parsing {}", crate::slashed(&db)))?;
        for entry in db.as_array().into_iter().flatten() {
            let dir = Path::new(entry["directory"].as_str().unwrap_or(""));
            let Some(file) = entry["file"].as_str().map(|f| dir.join(f)) else {
                continue;
            };
            if let Some(out) = entry["output"].as_str() {
                // Zephyr puts `misc/empty_file.c` into empty subsystem libraries that ninja skips.
                let empty = file.file_name().is_some_and(|n| n == "empty_file.c");
                index.partial |= !empty && !dir.join(out).is_file();
                let (ords, lto) = device_ords(&dir.join(out));
                index.lto |= lto;
                for (ord, defined) in ords {
                    let map = match defined {
                        true => &mut index.devices,
                        false => &mut index.objects,
                    };
                    map.entry(ord).or_default().push(file.clone());
                }
            }
            let text = fs::read(&file)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            index.sources.push((file, text));
        }

        // Only for compatibles no file claims: a symbol can depend on others it only uses.
        index.gated = crate::kconfig::gated_sources(index.sources.iter().map(|(f, _)| f.as_path()));
        index.gated.retain(|c, _| !index.drivers.contains_key(c));

        // The sources from memory, then every other file ninja recorded as read by the build.
        for (file, text) in &index.sources {
            compat_uses(file, text, &compats, &mut index.compat);
        }
        let known: HashSet<&Path> = index.sources.iter().map(|(f, _)| f.as_path()).collect();
        for file in ninja_deps(build) {
            if known.contains(file.as_path()) || file == gen_h {
                continue;
            }
            let Ok(bytes) = fs::read(&file) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            compat_uses(&file, &text, &compats, &mut index.compat);
        }
        Ok(index)
    }

    /// Every use of `node` found in the build, then the references to it in `doc` (read from `doc_path`).
    pub fn uses(&self, doc: &Doc, doc_path: &Path, node: &Node) -> Vec<Use> {
        let node = doc.resolve(node);
        let mut out = Vec::new();

        let ord = self.ords.get(&node.path);
        let compat_lines =
            || (node.compatibles()).flat_map(|c| self.drivers.get(&ident(c)).into_iter().flatten());
        // The line: its `DT_DRV_COMPAT`, else a `DEVICE_DT_DEFINE(DT_NODELABEL(<label>)` line.
        let define_line = |file: &PathBuf| {
            let text = &self.sources.iter().find(|(f, _)| f == file)?.1;
            let by_label = |l: &str| {
                l.contains("DEVICE_DT_DEFINE(")
                    && (node.labels.iter()).any(|n| names(l, &format!("DT_NODELABEL({n})")))
            };
            Some(text.lines().position(by_label)? + 1)
        };
        for file in ord.and_then(|o| self.devices.get(o)).into_iter().flatten() {
            let line = compat_lines().find(|(f, _)| f == file).map(|(_, l)| *l);
            out.push(Use {
                file: file.clone(),
                line: line.or_else(|| define_line(file)),
                how: How::Driver { built: true },
            });
        }
        let defined = !out.is_empty();
        for (file, line) in compat_lines().filter(|_| !defined) {
            let built = self.sources.iter().any(|(f, _)| f == file);
            out.push(Use {
                file: file.clone(),
                line: Some(*line),
                how: How::Driver { built },
            });
        }
        let built = out.iter().any(|u| u.how == How::Driver { built: true });
        let gated =
            (node.compatibles()).flat_map(|c| self.gated.get(&ident(c)).into_iter().flatten());
        for file in gated.filter(|_| !built) {
            if !out.iter().any(|u| &u.file == file) {
                out.push(Use {
                    file: file.clone(),
                    line: None,
                    how: How::Driver { built: true },
                });
            }
        }

        for c in node.compatibles() {
            out.extend(self.compat.get(&ident(c)).into_iter().flatten().cloned());
        }
        out.extend(self.linker_uses(node));
        out.extend(self.graph.get(&node.path).into_iter().flatten().cloned());

        for file in ord.and_then(|o| self.objects.get(o)).into_iter().flatten() {
            out.push(Use {
                file: file.clone(),
                line: None,
                how: How::Object,
            });
        }

        let refs = node_uses(doc, doc_path, node);
        let mut needles: Vec<String> = node
            .labels
            .iter()
            .map(|l| format!("DT_NODELABEL({l})"))
            .collect();
        for r in &refs {
            if let How::Node { node, prop } = &r.how {
                match node.as_str() {
                    "/aliases" => needles.push(format!("DT_ALIAS({})", ident(prop))),
                    "/chosen" => needles.push(format!("DT_CHOSEN({})", ident(prop))),
                    _ => {}
                }
            }
        }
        if node.path.starts_with('/') && node.path != "/" {
            needles.push(path_ident(&node.path));
        }
        for (file, text) in &self.sources {
            if !needles.iter().any(|n| text.contains(n.as_str())) {
                continue;
            }
            for (i, line) in text.lines().enumerate() {
                for n in needles.iter().filter(|n| names(line, n)) {
                    out.push(Use {
                        file: file.clone(),
                        line: Some(i + 1),
                        how: How::Text(n.clone()),
                    });
                }
            }
        }

        out.extend(refs);
        out
    }

    /// The compiled source whose object defines the node's device `__device_dts_ord_<N>`: the node
    /// becomes a Zephyr device in this build (exact).
    pub fn device(&self, path: &str) -> Option<&Path> {
        self.devices
            .get(self.ords.get(path)?)?
            .first()
            .map(PathBuf::as_path)
    }

    /// The nodes `path` depends on in Zephyr's dependency graph (`REQUIRES_ORDS`).
    pub fn requires(&self, path: &str) -> impl Iterator<Item = &str> {
        let uses = self.graph.get(path).into_iter().flatten();
        uses.filter_map(|u| match &u.how {
            How::Requires(p) => Some(p.as_str()),
            _ => None,
        })
    }

    /// Whether the build compiled the source `f`, a path with its links resolved.
    pub fn compiled(&self, f: &Path) -> bool {
        let same = |s: &PathBuf| {
            s.file_name() == f.file_name() && dunce::canonicalize(s).is_ok_and(|s| s == f)
        };
        self.sources.iter().any(|(s, _)| s == f || same(s))
    }

    /// The macros `devicetree_generated.h` defines for the node identifier `id`.
    pub fn defines(&self, id: &str) -> Option<&Defines> {
        self.defines.get(id)
    }

    /// Whether a compiled object references the device of `path` (exact).
    pub fn referenced(&self, path: &str) -> bool {
        let refs = self.ords.get(path).and_then(|o| self.objects.get(o));
        refs.is_some_and(|r| !r.is_empty())
    }

    /// Whether the object defining the device of `path` references the device of `dep`: its
    /// driver takes `dep` as a device (exact).
    pub fn takes(&self, path: &str, dep: &str) -> bool {
        let files = self.ords.get(path).and_then(|o| self.devices.get(o));
        let refs = self.ords.get(dep).and_then(|o| self.objects.get(o));
        files
            .zip(refs)
            .is_some_and(|(f, r)| f.iter().any(|f| r.contains(f)))
    }

    /// The `zephyr/linker.cmd` lines naming the node's `zephyr,memory-region`, each cut to the
    /// fragment from the name on: the region with its values decoded, or the output section, body
    /// elided.
    fn linker_uses(&self, node: &Node) -> Vec<Use> {
        let region = node
            .prop("zephyr,memory-region")
            .and_then(|p| p.strs().next());
        let (Some((file, text)), Some(region)) = (&self.tools.linker, region) else {
            return Vec::new();
        };
        let to = format!("> {region}");
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let Some(at) = word_at(line, region) else {
                continue;
            };
            let rest = &line[at..];
            let end = match (rest.find("LENGTH"), rest.find(&to)) {
                (Some(l), _) => rest[l..].find(')').map_or(rest.len(), |e| l + e + 1),
                (None, Some(t)) => t + to.len(),
                _ => rest.len(),
            };
            let mut frag =
                (self.tools.region_at(i + 1, region)).unwrap_or_else(|| rest[..end].to_string());
            if let (Some(a), Some(b)) = (frag.find('{'), frag.rfind('}'))
                && a < b
            {
                frag = format!("{}{{ … }}{}", &frag[..a], &frag[b + 1..]);
            }
            out.push(Use {
                file: file.clone(),
                line: Some(i + 1),
                how: How::Linker(frag),
            });
        }
        out
    }
}

/// The macros `devicetree_generated.h` defines for one node.
#[derive(Debug, Default)]
pub struct Defines {
    /// Its own macros that take no arguments, the node identifier cut off the name: (`_ORD`, `51`).
    pub own: Vec<(String, String)>,
    /// The other names that expand to its identifier: node labels, aliases, instances, chosen.
    pub names: Vec<String>,
}

/// The uses by node path and the [`Defines`] by node identifier.
type Graph = (HashMap<String, Vec<Use>>, HashMap<String, Defines>);

/// Zephyr's dependency graph from `devicetree_generated.h` (read from `file`): the entries of every
/// node's `<NODE_ID>_REQUIRES_ORDS` and `<NODE_ID>_SUPPORTS_ORDS` macros, one `\t<ord>, /* <path> */ \`
/// continuation line each, mapped to node paths through `ords`. Also each node's [`Defines`], by
/// node identifier.
fn graph(header: &str, ords: &HashMap<String, u32>, file: &Path) -> Graph {
    let ids: HashMap<String, &str> = ords.keys().map(|p| (path_ident(p), p.as_str())).collect();
    let paths: HashMap<u32, &str> = ords.iter().map(|(p, o)| (*o, p.as_str())).collect();
    let mut out: HashMap<String, Vec<Use>> = HashMap::new();
    let mut defines: HashMap<String, Defines> = HashMap::new();
    let mut cur: Option<(&str, bool)> = None;
    let mut block = "";
    for (i, l) in header.lines().enumerate() {
        if let Some(id) = l.strip_prefix(" * Node identifier: ") {
            block = id.trim();
        }
        if let Some(def) = l.strip_prefix("#define ") {
            let name = def.split_whitespace().next().unwrap_or("");
            let value = def[name.len()..].trim();
            let other = ["DT_N_NODELABEL_", "DT_N_ALIAS_", "DT_N_INST_", "DT_CHOSEN_"];
            let plain = !name.contains('(') && !value.ends_with('\\');
            if plain && other.iter().any(|o| name.starts_with(o)) && ids.contains_key(value) {
                defines
                    .entry(value.into())
                    .or_default()
                    .names
                    .push(name.into());
            } else if let Some(own) =
                (name.strip_prefix(block)).filter(|o| plain && o.starts_with('_'))
            {
                let own = (own.to_string(), value.to_string());
                defines.entry(block.into()).or_default().own.push(own);
            }
            cur = match (
                name.strip_suffix("_REQUIRES_ORDS"),
                name.strip_suffix("_SUPPORTS_ORDS"),
            ) {
                (Some(id), _) => ids.get(id).map(|p| (*p, true)),
                (_, Some(id)) => ids.get(id).map(|p| (*p, false)),
                _ => None,
            };
            continue;
        }
        let Some((node, requires)) = cur else {
            continue;
        };
        let ord = l.trim().split(',').next().and_then(|n| n.parse().ok());
        let Some(other) = ord.and_then(|o| paths.get(&o)) else {
            cur = None;
            continue;
        };
        let how = match requires {
            true => How::Requires(other.to_string()),
            false => How::RequiredBy(other.to_string()),
        };
        out.entry(node.to_string()).or_default().push(Use {
            file: file.to_path_buf(),
            line: Some(i + 1),
            how,
        });
        if !l.trim_end().ends_with('\\') {
            cur = None;
        }
    }
    (out, defines)
}

/// Every file the build read, from ninja's dependency log (`ninja -t deps`, read-only); empty when
/// ninja or its log is missing.
fn ninja_deps(build: &Path) -> Vec<PathBuf> {
    let out = Command::new("ninja")
        .arg("-C")
        .arg(build)
        .args(["-t", "deps"])
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        return Vec::new();
    };
    let files: BTreeSet<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("    "))
        .map(|p| build.join(p.trim()))
        .collect();
    files.into_iter().collect()
}

/// Adds the lines of `text` holding one of `compats` as a token, comment lines skipped. A
/// `#define DT_DRV_COMPAT` line also counts the `DT_INST` lines up to the next `DT_DRV_COMPAT`.
fn compat_uses(
    file: &Path,
    text: &str,
    compats: &HashSet<&str>,
    out: &mut HashMap<String, Vec<Use>>,
) {
    let lines: Vec<&str> = text.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.starts_with('*') || t.starts_with("/*") || t.starts_with("//") {
            continue;
        }
        let mut seen: Vec<&str> = Vec::new();
        for w in t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if seen.contains(&w) || !compats.contains(w) {
                continue;
            }
            seen.push(w);
            let mut what = t.to_string();
            if drv_compat(t) == Some(w) {
                let inst = |l: &&&str| {
                    ["DT_INST", "DT_DRV_INST", "DT_ANY_INST"]
                        .iter()
                        .any(|m| l.contains(m))
                };
                let n = (lines[i + 1..].iter())
                    .take_while(|l| !l.contains("DT_DRV_COMPAT"))
                    .filter(inst)
                    .count();
                what = format!("{what}  (+{n} DT_INST lines)");
            }
            out.entry(w.to_string()).or_default().push(Use {
                file: file.to_path_buf(),
                line: Some(i + 1),
                how: How::Compat(what),
            });
        }
    }
}

/// The byte offset of `word` in `line` as a whole identifier.
fn word_at(line: &str, word: &str) -> Option<usize> {
    let id = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (line.match_indices(word).map(|(i, _)| i))
        .find(|&i| !line[..i].ends_with(id) && !line[i + word.len()..].starts_with(id))
}

/// Properties in `doc` that reference `node` by one of its labels or its path.
pub fn node_uses(doc: &Doc, doc_path: &Path, node: &Node) -> Vec<Use> {
    let is_ref = |r: &str| r == node.path || node.labels.iter().any(|l| l == r);
    let mut out = Vec::new();
    for n in doc.walk() {
        for p in &n.props {
            // A path string counts too, as in `/aliases`.
            if p.refs().into_iter().any(is_ref) || p.strs().any(|s| s == node.path) {
                let how = How::Node {
                    node: n.path.clone(),
                    prop: p.name.clone(),
                };
                out.push(Use {
                    file: doc_path.to_path_buf(),
                    line: Some(p.row + 1),
                    how,
                });
            }
        }
    }
    out
}

/// Adds every `#define DT_DRV_COMPAT <value>` in the `.c` and `.h` files under `dir`.
fn scan_drivers(dir: &Path, out: &mut HashMap<String, Vec<(PathBuf, usize)>>) {
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        let path = entry.path();
        if !matches!(path.extension().and_then(|e| e.to_str()), Some("c" | "h")) {
            continue;
        }
        let Ok(bytes) = fs::read(path) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        for (i, line) in text.lines().enumerate() {
            if let Some(compat) = drv_compat(line) {
                out.entry(compat.to_string())
                    .or_default()
                    .push((path.to_owned(), i + 1));
            }
        }
    }
}

/// The value of a `#define DT_DRV_COMPAT <value>` line.
fn drv_compat(line: &str) -> Option<&str> {
    let mut words = line.trim_start().strip_prefix('#')?.split_whitespace();
    (words.next()? == "define" && words.next()? == "DT_DRV_COMPAT")
        .then(|| words.next())
        .flatten()
}

/// The node path to ordinal table in the comment heading `devicetree_generated.h`.
pub(crate) fn ords(header: &str) -> HashMap<String, u32> {
    header
        .lines()
        .skip_while(|l| !l.contains("Node dependency ordering"))
        .skip(1)
        .map_while(|l| {
            let mut words = l.strip_prefix(" *")?.split_whitespace();
            Some((words.next()?.parse().ok()?, words.next()?.to_string()))
        })
        .map(|(ord, path)| (path, ord))
        .collect()
}

/// The ordinals of the `__device_dts_ord_<N>` symbols in an object file, each with whether the
/// object defines it (true) or leaves it undefined, and whether the object is GCC LTO bitcode.
fn device_ords(obj: &Path) -> (Vec<(u32, bool)>, bool) {
    let Ok(data) = fs::read(obj) else {
        return (Vec::new(), false);
    };
    let Ok(file) = object::File::parse(&*data) else {
        return (Vec::new(), false);
    };
    let ords = file
        .symbols()
        .filter_map(|s| {
            let ord = s.name().ok()?.strip_prefix("__device_dts_ord_")?;
            Some((ord.parse().ok()?, !s.is_undefined()))
        })
        .collect();
    (
        ords,
        file.symbols().any(|s| s.name() == Ok("__gnu_lto_slim")),
    )
}

/// Whether `line` holds `needle` not followed by a letter, a digit or a child's `_S_`.
fn names(line: &str, needle: &str) -> bool {
    line.match_indices(needle).any(|(i, _)| {
        let rest = &line[i + needle.len()..];
        !rest.starts_with(|c: char| c.is_ascii_alphanumeric()) && !rest.starts_with("_S_")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{Cell, Piece, Property};

    fn prop(name: &str, value: Vec<Piece>, row: usize) -> Property {
        Property {
            name: name.into(),
            value,
            row,
            ..Default::default()
        }
    }

    /// `uart4` and `/chosen` as in the MP135 `zephyr.dts`, plus a node pointing at it by phandle.
    fn doc() -> Doc {
        let uart4 = Node {
            name: "serial@40010000".into(),
            path: "/soc/serial@40010000".into(),
            labels: vec!["uart4".into()],
            props: vec![prop(
                "compatible",
                vec![Piece::Str("st,stm32-uart".into())],
                3,
            )],
            ..Default::default()
        };
        let soc = Node {
            name: "soc".into(),
            path: "/soc".into(),
            children: vec![uart4],
            ..Default::default()
        };
        let chosen = Node {
            name: "chosen".into(),
            path: "/chosen".into(),
            props: vec![
                prop("zephyr,console", vec![Piece::Ref("uart4".into())], 10),
                prop("zephyr,flash", vec![Piece::Ref("flash0".into())], 11),
            ],
            ..Default::default()
        };
        let user = Node {
            name: "&dma1".into(),
            path: "&dma1".into(),
            props: vec![prop(
                "peer",
                vec![Piece::Cells {
                    bits: 32,
                    cells: vec![Cell::Ref("/soc/serial@40010000".into()), Cell::Num(1)],
                }],
                20,
            )],
            ..Default::default()
        };
        let root = Node {
            name: "/".into(),
            path: "/".into(),
            children: vec![chosen, soc],
            ..Default::default()
        };
        Doc {
            nodes: vec![root, user],
            ..Default::default()
        }
    }

    #[test]
    fn small_helpers() {
        assert_eq!(
            drv_compat("#define DT_DRV_COMPAT st_stm32_uart"),
            Some("st_stm32_uart")
        );
        assert_eq!(
            drv_compat("  # define  DT_DRV_COMPAT\tst_stm32_uart /* x */"),
            Some("st_stm32_uart")
        );
        assert_eq!(drv_compat("#define DT_DRV_COMPAT_X st_stm32_uart"), None);
        assert_eq!(drv_compat("#undef DT_DRV_COMPAT"), None);
        assert!(names(
            "x = DT_N_S_soc_S_serial_40010000_P_reg;",
            "DT_N_S_soc_S_serial_40010000"
        ));
        assert!(!names(
            "x = DT_N_S_soc_S_serial_400100001;",
            "DT_N_S_soc_S_serial_40010000"
        ));
        let header = "/*\n * Node dependency ordering (ordinal and path):\n *   0   /\n *   59  /soc/serial@40010000\n *\n */\n#define DT_N_ORD 0\n";
        assert_eq!(
            ords(header),
            HashMap::from([("/".into(), 0), ("/soc/serial@40010000".into(), 59)])
        );
        let header = header.to_string()
            + " * Node identifier: DT_N_S_soc_S_serial_40010000\n"
            + "#define DT_N_S_soc_S_serial_40010000_ORD 59\n"
            + "#define DT_N_S_soc_S_serial_40010000_REQUIRES_ORDS \\\n\t0, /* / */\n"
            + "#define DT_N_S_soc_S_serial_40010000_FOREACH_REG(fn) fn(0)\n"
            + "#define DT_N_NODELABEL_uart4 DT_N_S_soc_S_serial_40010000\n"
            + "#define DT_N_NODELABEL_DT_N_S_soc_S_serial_40010000_IDX_0_C_TOKEN uart4\n"
            + "#define DT_N_S_soc_S_serial_40010000_P_reg {1, 2}\n"
            + "#define DT_CHOSEN_zephyr_console DT_N_S_soc_S_serial_40010000\n";
        let (graph, defines) = graph(&header, &ords(&header), Path::new("h"));
        assert_eq!(graph["/soc/serial@40010000"].len(), 1);
        let d = &defines["DT_N_S_soc_S_serial_40010000"];
        assert_eq!(
            d.own,
            [("_ORD", "59"), ("_P_reg", "{1, 2}")].map(|(n, v)| (n.into(), v.into()))
        );
        assert_eq!(
            d.names,
            ["DT_N_NODELABEL_uart4", "DT_CHOSEN_zephyr_console"]
        );
    }

    #[test]
    fn referencing_nodes() {
        let doc = doc();
        let uart4 = doc.find_label("uart4").unwrap();
        let mut found: Vec<_> = node_uses(&doc, Path::new("zephyr.dts"), uart4)
            .into_iter()
            .map(|u| (u.line, u.how))
            .collect();
        found.sort_by_key(|(line, _)| *line);
        assert_eq!(
            found,
            [
                (
                    Some(11),
                    How::Node {
                        node: "/chosen".into(),
                        prop: "zephyr,console".into()
                    }
                ),
                (
                    Some(21),
                    How::Node {
                        node: "&dma1".into(),
                        prop: "peer".into()
                    }
                ),
            ]
        );
    }

    /// The `samples/synchronization` build for `stm32mp135f_dk`.
    #[test]
    fn exact_uses_in_mp135_build() {
        let Some((ws, build)) = crate::build_in("zephyr/build") else {
            return;
        };
        let (build, base) = (build.as_path(), &ws.join("zephyr"));
        if !build.join("compile_commands.json").exists() {
            eprintln!("skipped: no build at {}", build.display());
            return;
        }
        let t = std::time::Instant::now();
        let index = Index::new(build, base, None).unwrap();
        eprintln!("usage index: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let kconfig = crate::kconfig::Index::new(build, base, None).unwrap();
        eprintln!("kconfig index: {:?}", t.elapsed());
        let dts = build.join("zephyr/zephyr.dts");
        let doc = crate::source::parse(&fs::read_to_string(&dts).unwrap());
        let uses = |label: &str| {
            let t = std::time::Instant::now();
            let n = doc.find_label(label).unwrap();
            let mut u = index.uses(&doc, &dts, n);
            u.extend(kconfig.uses(&doc, n));
            eprintln!("{label}: {} uses in {:?}", u.len(), t.elapsed());
            for x in &u {
                eprintln!("  {}:{:?} {:?}", x.file.display(), x.line, x.how);
            }
            u
        };
        let has = |u: &[Use], file: &str, f: &dyn Fn(&How) -> bool| {
            u.iter().any(|u| u.file.ends_with(file) && f(&u.how))
        };

        let sysram = uses("sysram");
        assert!(
            sysram.contains(&Use {
                file: build.join("zephyr/include/generated/zephyr/devicetree_generated.h"),
                line: sysram
                    .iter()
                    .find_map(|u| u.line.filter(|_| matches!(u.how, How::Requires(_)))),
                how: How::Requires("/soc".into()),
            })
        );
        assert_eq!(
            sysram
                .iter()
                .filter(|u| matches!(u.how, How::Requires(_)))
                .count(),
            1
        );
        assert!(!sysram.iter().any(|u| matches!(u.how, How::RequiredBy(_))));
        assert!(has(
            &sysram,
            "include/zephyr/linker/devicetree_regions.h",
            &|h| { matches!(h, How::Compat(t) if t.contains("zephyr_memory_region")) }
        ));
        assert!(has(&sysram, "zephyr/linker.cmd", &|h| {
            *h == How::Linker("SYSRAM (rw) : ORIGIN = 0x2ffe0000, LENGTH = 112 KiB".into())
        }));
        assert!(has(&sysram, "zephyr/linker.cmd", &|h| {
            *h == How::Linker("SYSRAM (NOLOAD) : { … } > SYSRAM".into())
        }));

        let uart4 = uses("uart4");
        assert!(has(&uart4, "drivers/serial/uart_stm32.c", &|h| {
            matches!(h, How::Compat(t) if t.starts_with("#define DT_DRV_COMPAT st_stm32_uart  (+"))
        }));
        assert!(has(&uart4, "drivers/console/uart_console.c", &|h| *h
            == How::Object));
        // The lines naming `DT_HAS` symbols are the Kconfig report's; a `dt_compat_*` call is a use.
        assert!(has(&uart4, "drivers/serial/Kconfig.stm32", &|h| {
            matches!(h, How::Kconfig(t) if t.contains("dt_compat_any_has_prop"))
        }));
        assert!(!has(&uart4, "Kconfig.stm32", &|h| {
            matches!(h, How::Kconfig(t) if t.contains("DT_HAS_"))
        }));
        assert!(
            uart4
                .iter()
                .any(|u| u.how == How::Requires("/soc/rcc@50000000".into()))
        );
        // `/chosen` points at uart4 by path, which Zephyr does not count as a dependency.
        assert!(!uart4.iter().any(|u| matches!(u.how, How::RequiredBy(_))));

        let rcc = uses("rcc");
        let by = rcc.iter().filter(|u| matches!(u.how, How::RequiredBy(_)));
        assert!(by.count() > 20);
    }

    /// A GCC LTO object holds no device symbols and says so.
    #[test]
    // The host gcc writes ELF objects on Linux only.
    #[cfg(target_os = "linux")]
    fn lto_objects_are_told() {
        let dir = std::env::temp_dir().join(format!("{}-usage-lto", crate::NAME));
        fs::create_dir_all(&dir).unwrap();
        let c = dir.join("a.c");
        fs::write(
            &c,
            "extern int __device_dts_ord_5; int *p = &__device_dts_ord_5;\n",
        )
        .unwrap();
        let o = dir.join("a.o");
        let gcc = std::process::Command::new("gcc")
            .args(["-flto", "-c"])
            .arg(&c)
            .arg("-o")
            .arg(&o)
            .status();
        if !gcc.is_ok_and(|s| s.success()) {
            return;
        }
        assert_eq!(device_ords(&o), (Vec::new(), true));
    }

    /// A macro of a node's child names the child, not the node or the root.
    #[test]
    fn child_macros_name_only_the_child() {
        let index = Index {
            sources: vec![(
                "main.c".into(),
                "x = DT_N_S_soc_S_serial_40010000_P_reg;".into(),
            )],
            ..Default::default()
        };
        let doc = doc();
        let named = |path: &str| {
            let uses = index.uses(&doc, Path::new("x.dts"), doc.find_path(path).unwrap());
            uses.iter().any(|u| matches!(u.how, How::Text(_)))
        };
        assert_eq!(
            (named("/"), named("/soc"), named("/soc/serial@40010000")),
            (false, false, true)
        );
    }

    /// nrfx drivers (`DT_NODELABEL(uart##idx)`) and the STM32N6 RCC (`DEVICE_DT_DEFINE(DT_NODELABEL(rcc))`)
    /// define no `DT_DRV_COMPAT`; the object defining `__device_dts_ord_<N>` names them.
    #[test]
    fn driver_from_defined_device() {
        // uart_nrfx_uarte.c defines it through a macro of the instance number, so no line names it.
        for (build, label, file, line) in [
            (
                "nrf54h20dk-all",
                "uart136",
                "drivers/serial/uart_nrfx_uarte.c",
                None,
            ),
            (
                "stm32n6570_dk-all",
                "rcc",
                "drivers/clock_control/clock_stm32_ll_n6.c",
                Some(1056),
            ),
        ] {
            let Some((ws, build)) = crate::big_build(build) else {
                return;
            };
            let index = Index::new(&build, &ws.join("zephyr"), None).unwrap();
            let dts = build.join("zephyr/zephyr.dts");
            let doc = crate::source::parse(&fs::read_to_string(&dts).unwrap());
            let uses = index.uses(&doc, &dts, doc.find_label(label).unwrap());
            let drivers: Vec<_> = (uses.iter())
                .filter(|u| matches!(u.how, How::Driver { .. }))
                .collect();
            assert_eq!(drivers.len(), 1, "{label}: {drivers:#?}");
            assert!(drivers[0].file.ends_with(file), "{label}: {drivers:#?}");
            assert_eq!(drivers[0].how, How::Driver { built: true });
            assert_eq!(drivers[0].line, line);
        }
    }

    #[test]
    fn uart4_in_mp135_build() {
        let Some((ws, build)) = crate::build_in("zephyr/build") else {
            return;
        };
        let (build, base) = (build.as_path(), &ws.join("zephyr"));
        if !build.join("compile_commands.json").exists() {
            eprintln!("skipped: no build at {}", build.display());
            return;
        }
        let index = Index::new(build, base, None).unwrap();
        let doc = doc();
        let uses = index.uses(
            &doc,
            Path::new("zephyr.dts"),
            doc.find_label("uart4").unwrap(),
        );
        let has =
            |file: &str, how: &How| uses.iter().any(|u| u.file.ends_with(file) && u.how == *how);
        assert!(
            has("drivers/serial/uart_stm32.c", &How::Driver { built: true }),
            "{uses:#?}"
        );
        assert!(
            has("drivers/console/uart_console.c", &How::Object),
            "{uses:#?}"
        );
        assert!(
            has(
                "drivers/console/uart_console.c",
                &How::Text("DT_CHOSEN(zephyr_console)".into())
            ),
            "{uses:#?}"
        );
    }

    /// Devices whose drivers take a dependency that is not ready: the chain to the first broken
    /// link. d requires the disabled c too, but its driver does not take c as a device.
    #[test]
    fn not_ready_chains() {
        let doc = crate::source::parse(
            "/ {\n a: a { };\n b: b { };\n c: c { status = \"disabled\"; };\n d: d { };\n\
             e: e { zephyr,deferred-init; };\n f: f { };\n};\n",
        );
        let n = ["/a", "/b", "/c", "/d", "/e", "/f"];
        let ords = (n.iter().zip(1..))
            .map(|(p, o)| (p.to_string(), o))
            .collect();
        let files = |f: &str| vec![PathBuf::from(f)];
        let req = |p: &str| {
            vec![Use {
                file: PathBuf::new(),
                line: None,
                how: How::Requires(p.into()),
            }]
        };
        let index = Index {
            ords,
            devices: (1..=6)
                .filter(|o| *o != 3)
                .map(|o| (o, files(&format!("{o}.c"))))
                .collect(),
            objects: HashMap::from([(2, files("1.c")), (3, files("2.c")), (5, files("6.c"))]),
            graph: [("/a", "/b"), ("/b", "/c"), ("/d", "/c"), ("/f", "/e")]
                .map(|(p, r)| (p.to_string(), req(r)))
                .into(),
            ..Index::default()
        };
        let kconfig = crate::kconfig::Index::default();
        let found = crate::effect::not_ready(&doc, &index, &kconfig, Path::new("app.overlay"));
        let messages: Vec<&str> = found.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "a not ready at boot: b needs c, which is disabled",
                "b not ready at boot: c is disabled",
                "f not ready at boot: e starts only on device_init()",
            ]
        );
        assert_eq!(found[0].chain, ["a", "b", "c", "is disabled"]);
        assert_eq!(found[1].fix, "set status = \"okay\" on c in app.overlay");
        let enable = crate::check::Edit::Enable("/c".into());
        assert_eq!(found[1].edit, Some(enable));
    }
}
