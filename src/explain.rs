//! Decode devicetree errors in a Zephyr build log.
//!
//! Three forms: compiler and linker errors naming `__device_dts_ord_<N>` or a `DT_...` macro, and
//! edtlib errors printed while CMake configures. Each is checked against the build (node status and
//! where it is set, driver, property, label, alias, chosen entry) and ends in a file and line to edit.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::api::{ident, path_ident};
use crate::build::{self, Build};
use crate::kconfig::{self, Value, Why};
use crate::project::Project;
use crate::source::{self, Doc, Node, Origin};
use crate::usage::{self, How, Index};

/// A file and 1-based line, with the line's text (trimmed) when the file could be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Loc {
    pub file: PathBuf,
    pub line: usize,
    pub text: Option<String>,
}

/// One fact checked against the build; `ok` false marks a likely cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub ok: bool,
    pub what: String,
    /// Where the fact is set in the sources.
    pub at: Option<Loc>,
}

/// What to change, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub what: String,
    pub at: Loc,
}

/// One devicetree error found in a build log, decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Explained {
    /// 1-based line of `raw[0]` in the log.
    pub line: usize,
    /// The error line and the note lines after it, escape codes removed.
    pub raw: Vec<String>,
    /// What the error is about: the undeclared symbol, or `devicetree error`.
    pub symbol: String,
    /// The symbol decoded, e.g. `device object of dependency ordinal 59`; for an edtlib error a
    /// gloss of its message, or the message itself.
    pub meaning: String,
    /// Node path; when the build lacks the node, the path decoded from the macro name.
    pub node: Option<String>,
    pub labels: Vec<String>,
    pub prop: Option<String>,
    /// The code that names the node, from the error's own notes.
    pub used_at: Option<Loc>,
    pub checks: Vec<Check>,
    pub fix: Option<Fix>,
    /// A kernel log line's severity; a build error has none, and is an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<crate::check::Severity>,
    /// The pin a kernel log line says the kernel refused to the node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

/// The build data errors are checked against. Any part may be empty: a failed configure leaves no
/// `zephyr.dts`.
#[derive(Debug, Default)]
pub struct Context {
    /// The merged `zephyr.dts`, parsed.
    pub doc: Doc,
    pub dts: PathBuf,
    /// Dependency ordinal to node path, from `devicetree_generated.h`.
    pub ords: HashMap<u32, String>,
    /// Origin comments are relative to this directory (the west workspace).
    pub root: PathBuf,
    pub overlays: Vec<PathBuf>,
    /// The overlay a new block goes into.
    pub overlay: Option<PathBuf>,
    pub app_dir: Option<PathBuf>,
    /// The Kconfig fragment read last, where a line added wins.
    pub conf: Option<PathBuf>,
    /// The build's Kconfig symbols and `.config` values; `None` leaves the driver fix out.
    pub kconfig: Option<kconfig::Index>,
    /// Every node label: from `doc`, or from `zephyr.dts.pre` when configure failed.
    pub labels: Vec<String>,
    /// Drivers and whether they are built; `None` skips the driver check.
    pub index: Option<Index>,
}

impl Context {
    /// Reads what the build in `dir` (a build directory, or an application directory with `build/`)
    /// left behind. Never fails: what is missing stays empty.
    pub fn load(dir: &Path) -> Context {
        let Ok(b) = build::discover(dir) else {
            let labels = [dir.to_path_buf(), dir.join("build")]
                .iter()
                .find_map(|d| fs::read_to_string(d.join("zephyr/zephyr.dts.pre")).ok())
                .map(|t| defined_labels(&t))
                .unwrap_or_default();
            return Context {
                labels,
                ..Context::default()
            };
        };
        let doc = source::parse(&fs::read_to_string(&b.dts).unwrap_or_default());
        Context {
            labels: doc.walk().flat_map(|n| n.labels.iter().cloned()).collect(),
            index: Index::new(&b.dir, &b.zephyr_base, Some(&b.app_dir)).ok(),
            kconfig: kconfig::Index::new(&b.dir, &b.zephyr_base, Some(&b.app_dir)).ok(),
            doc,
            ..Context::of(&b, b.west_root.clone())
        }
    }

    /// What build `b` left besides its tree and scans, origin comments read against `root`, else,
    /// as Zephyr writes them without west, against the parent of the Zephyr tree.
    fn of(b: &Build, root: Option<PathBuf>) -> Context {
        let header = b
            .dir
            .join("zephyr/include/generated/zephyr/devicetree_generated.h");
        Context {
            ords: ords(&fs::read_to_string(header).unwrap_or_default()),
            root: root.unwrap_or_else(|| {
                b.zephyr_base
                    .parent()
                    .unwrap_or(Path::new("/"))
                    .to_path_buf()
            }),
            overlay: Some(build::edit_overlay(b)),
            overlays: b.overlays.clone(),
            app_dir: Some(b.app_dir.clone()),
            conf: b.conf_file.clone(),
            dts: b.dts.clone(),
            ..Context::default()
        }
    }

    fn origin(&self, o: &Origin) -> Loc {
        Loc::read(&self.root.join(&o.file), o.line)
    }
}

/// Every devicetree error in `log`, checked against the open project `p` and its build: its tree,
/// its scans and its workspace, else the parent of the Zephyr tree. Nothing without a build.
pub fn in_project(log: &str, p: &Project) -> Vec<Explained> {
    let Some(b) = p.build() else {
        return Vec::new();
    };
    let ctx = Context {
        labels: p
            .merged
            .walk()
            .flat_map(|n| n.labels.iter().cloned())
            .collect(),
        ..Context::of(b, p.root.clone())
    };
    let kconfig = p.kconfig.as_ref().and_then(|k| k.as_ref().ok());
    explain_with(log, &ctx, &p.merged, p.index(), kconfig)
}

/// Dependency ordinal to node path, from the comment heading `devicetree_generated.h`.
pub fn ords(header: &str) -> HashMap<u32, String> {
    usage::ords(header)
        .into_iter()
        .map(|(path, ord)| (ord, path))
        .collect()
}

/// Every devicetree error in `log`, in log order, checked against `ctx`.
pub fn explain(log: &str, ctx: &Context) -> Vec<Explained> {
    explain_with(log, ctx, &ctx.doc, ctx.index.as_ref(), ctx.kconfig.as_ref())
}

/// [`explain`] with the tree and the scans given apart from the rest of `ctx`.
fn explain_with(
    log: &str,
    ctx: &Context,
    doc: &Doc,
    index: Option<&Index>,
    kconfig: Option<&kconfig::Index>,
) -> Vec<Explained> {
    static ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\S.*?):(\d+):(?:\d+:)? (?:fatal )?error: .*?[`'‘]((?:__device_dts_ord_|DT_)\w+)['’]").unwrap()
    });
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:(\S+?):(\d+):)?.*?(?:undefined reference to [`'‘]|undefined symbol: )((?:__device_dts_ord_|DT_)\w+)",
        )
        .unwrap()
    });
    static CONFIGURE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:devicetree error|devicetree\.e?dtlib\.E?DTError): (.+)$").unwrap()
    });
    static OVERLAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^-- Found devicetree overlay: (.+)$").unwrap());
    // C mistakes that keep a devicetree macro from expanding.
    static CAUSE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            // gcc and clang in C, then gcc in C++.
            r#"^\S.*?:\d+:(?:\d+:)? error: ((?:implicit declaration of function|call to undeclared function) [`'‘](\w+)['’]"#,
            r#"|[`'‘]((?:DEVICE_|GPIO_|SPI_|I2C_|PWM_|ADC_|PINCTRL_)?DT_\w+)['’] was not declared in this scope"#,
            r#"|stray '@' in program|pasting "DT_N_\w*" and "\("|size of unnamed array is negative)"#
        ))
        .unwrap()
    });

    let lines: Vec<String> = strip_ansi_escapes::strip_str(log)
        .lines()
        .map(str::to_string)
        .collect();
    let mut overlays: Vec<PathBuf> = ctx.overlays.iter().map(|p| normalize(p)).collect();
    for c in lines.iter().filter_map(|l| OVERLAY.captures(l)) {
        let p = normalize(Path::new(c[1].trim()));
        if !overlays.contains(&p) {
            overlays.push(p);
        }
    }
    let at = Sources {
        ctx,
        doc,
        index,
        kconfig,
        drivers: RefCell::default(),
        overlay: ctx.overlay.clone().or_else(|| overlays.last().cloned()),
        overlays,
    };

    let mut out = Vec::new();
    // The source lines a C mistake was found at: the errors that follow from it there are left out.
    let mut caused: Vec<(PathBuf, usize)> = Vec::new();
    let key = |l: &Option<Loc>| l.as_ref().map(|l| (l.file.clone(), l.line));
    for (i, line) in lines.iter().enumerate() {
        let block = || {
            let end = (i + 1..lines.len())
                .find(|&j| !note_or_excerpt(&lines[j]))
                .unwrap_or(lines.len());
            lines[i..end].to_vec()
        };
        if let Some(c) = CAUSE.captures(line) {
            let raw = block();
            let used_at = used_at(&raw);
            if key(&used_at).is_some_and(|k| caused.contains(&k)) {
                continue;
            }
            if let Some(e) = at.cause(&c, i + 1, raw, used_at, &lines[i..]) {
                caused.extend(key(&e.used_at));
                out.push(e);
                continue;
            }
            // An undeclared function made of a broken macro name follows from another error.
            if c.get(2)
                .is_some_and(|m| m.as_str().starts_with("__device_dts_ord_"))
            {
                continue;
            }
        }
        if let Some(c) = ERROR.captures(line) {
            let raw = block();
            let used_at = used_at(&raw);
            if key(&used_at).is_some_and(|k| caused.contains(&k)) {
                continue;
            }
            out.push(at.symbol(&c[3], i + 1, raw, used_at));
        } else if let Some(c) = LINK.captures(line) {
            let used_at = c.get(1).zip(c.get(2)).map(|(f, l)| Loc {
                file: PathBuf::from(f.as_str()),
                line: l.as_str().parse().unwrap_or(0),
                text: None,
            });
            out.push(at.symbol(&c[3], i + 1, vec![line.clone()], used_at));
        } else if let Some(c) = CONFIGURE.captures(line) {
            out.push(at.configure(&c[1], i + 1, line.clone()));
        }
    }
    out
}

/// A gcc note or source excerpt line that belongs to the error above it.
fn note_or_excerpt(line: &str) -> bool {
    static NOTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\S.*?:\d+:\d+: note: |^\s*\d* \|").unwrap());
    NOTE.is_match(line)
}

/// The first place in a gcc error block outside Zephyr's headers, with its source excerpt.
fn used_at(block: &[String]) -> Option<Loc> {
    static LOC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\S.*?):(\d+):\d+: (?:note|error|fatal error): ").unwrap());
    static EXCERPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+ \| (.*)$").unwrap());
    block.iter().enumerate().find_map(|(i, l)| {
        let c = LOC.captures(l)?;
        let file = &c[1];
        if file.contains("/include/zephyr/") || file.ends_with("devicetree_generated.h") {
            return None;
        }
        Some(Loc {
            file: PathBuf::from(file),
            line: c[2].parse().ok()?,
            text: block
                .get(i + 1)
                .and_then(|n| EXCERPT.captures(n))
                .map(|e| e[1].trim().to_string()),
        })
    })
}

/// How a macro names its node.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    Ord(u32),
    Path,
    Label(String),
    Alias(String),
    Chosen(String),
    /// Instance number and compatible, in identifier form, or `DT_DRV_COMPAT` left undefined.
    Inst(u32, String),
}

/// A `DT_...` macro name taken apart.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Macro {
    name: Name,
    /// The node path: found in the build, else decoded from the name.
    path: Option<String>,
    /// The property as named in the build when found, else with `-` for `_`.
    prop: Option<String>,
    /// What follows the node or property, e.g. `_IDX_0_PH_ORD`.
    tail: String,
}

/// Macro suffixes that end a node name when the build does not know the name.
const NODE_ENDS: &[&str] = &[
    "_P_",
    "_ORD",
    "_EXISTS",
    "_REG_",
    "_IRQ_",
    "_PINCTRL_",
    "_FOREACH_",
    "_PARENT",
    "_GPARENT",
    "_CHILD_",
    "_COMPAT_",
    "_STATUS_",
    "_FULL_NAME",
    "_PATH",
    "_HASH",
    "_REQUIRES_",
    "_SUPPORTS_",
    "_NODELABEL_",
    "_RANGES_",
    "_DMA_RANGES_",
    "_BUS",
];

/// Macro suffixes that end a property name when the node does not have it.
const PROP_ENDS: &[&str] = &[
    "_IDX_",
    "_LEN",
    "_EXISTS",
    "_ENUM_",
    "_NAME_",
    "_FOREACH_",
    "_STRING_",
    "_ORD",
    "_VAL_",
    "_PH",
    "_FULL_",
];

impl Macro {
    /// Decodes a macro name without its `DT_` prefix, e.g. `N_ALIAS_led0_P_gpios_IDX_0_PH`, using the
    /// build's names to split it where underscores are ambiguous (gen_defines.py `str2ident`).
    fn decode(name: &str, doc: &Doc, ords: &HashMap<u32, String>) -> Option<Macro> {
        let prop_names = |path: &str| -> Vec<(String, String)> {
            doc.find_path(path)
                .map(|n| {
                    n.props
                        .iter()
                        .map(|p| (ident(&p.name), p.name.clone()))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (name, rest) = if let Some(r) = name.strip_prefix("N_NODELABEL_") {
            let labels: Vec<(String, String)> = doc
                .walk()
                .flat_map(|n| &n.labels)
                .map(|l| (ident(l), l.clone()))
                .collect();
            let (found, id, rest) = split(r, &labels, NODE_ENDS);
            (Name::Label(found.unwrap_or(id)), rest)
        } else if let Some(r) = name.strip_prefix("N_ALIAS_") {
            let (found, id, rest) = split(r, &prop_names("/aliases"), NODE_ENDS);
            (Name::Alias(found.unwrap_or(id)), rest)
        } else if let Some(r) = name
            .strip_prefix("CHOSEN_")
            .or_else(|| name.strip_prefix("N_CHOSEN_"))
        {
            let (found, id, rest) = split(r, &prop_names("/chosen"), NODE_ENDS);
            (Name::Chosen(found.unwrap_or(id)), rest)
        } else if let Some(r) = name.strip_prefix("N_INST_") {
            let (n, r) = r.split_once('_')?;
            let n = n.parse().ok()?;
            if let Some(rest) = r.strip_prefix("DT_DRV_COMPAT") {
                (Name::Inst(n, "DT_DRV_COMPAT".into()), rest)
            } else {
                let compats: Vec<(String, String)> = (doc.walk())
                    .flat_map(|n| n.compatibles())
                    .map(|c| (ident(c), ident(c)))
                    .collect();
                let (found, id, rest) = split(r, &compats, NODE_ENDS);
                (Name::Inst(n, found.unwrap_or(id)), rest)
            }
        } else if name == "N" || name.starts_with("N_") {
            (Name::Path, name)
        } else {
            return None;
        };
        let (path, rest) = match &name {
            Name::Path => {
                let known: Vec<(String, String)> = doc
                    .walk()
                    .map(|n| n.path.clone())
                    .chain(ords.values().cloned())
                    .filter(|p| p.starts_with('/'))
                    .map(|p| (path_ident(&p)[3..].to_string(), p))
                    .collect();
                let (found, id, rest) = split(rest, &known, NODE_ENDS);
                let path = found.unwrap_or_else(|| match id.strip_prefix("N_S_") {
                    Some(p) => format!("/{}", p.replace("_S_", "/")),
                    None => "/".into(),
                });
                (Some(path), rest)
            }
            Name::Label(l) => (doc.find_label(l).map(|n| n.path.clone()), rest),
            Name::Alias(a) => (target(doc, "/aliases", a).map(|n| n.path.clone()), rest),
            Name::Chosen(c) => (target(doc, "/chosen", c).map(|n| n.path.clone()), rest),
            Name::Ord(_) | Name::Inst(..) => (None, rest),
        };
        let (prop, tail) = match rest.strip_prefix("_P_") {
            Some(r) => {
                let known = path.as_deref().map(prop_names).unwrap_or_default();
                let (found, id, tail) = split(r, &known, PROP_ENDS);
                (Some(found.unwrap_or_else(|| id.replace('_', "-"))), tail)
            }
            None => (None, rest),
        };
        Some(Macro {
            name,
            path,
            prop,
            tail: tail.to_string(),
        })
    }
}

/// Splits `rest` at the end of a name: the longest known identifier followed by nothing or `_`
/// (not a child `_S_`), giving its value; else at the first of `ends`, giving no value.
fn split<'a>(
    rest: &'a str,
    known: &[(String, String)],
    ends: &[&str],
) -> (Option<String>, String, &'a str) {
    let best = known
        .iter()
        .filter(|(id, _)| {
            rest.strip_prefix(id.as_str())
                .is_some_and(|r| r.is_empty() || (r.starts_with('_') && !r.starts_with("_S_")))
        })
        .max_by_key(|(id, _)| id.len());
    if let Some((id, value)) = best {
        return (Some(value.clone()), id.clone(), &rest[id.len()..]);
    }
    let end = ends
        .iter()
        .filter_map(|e| rest.find(e))
        .min()
        .unwrap_or(rest.len());
    (None, rest[..end].to_string(), &rest[end..])
}

/// `tail` in words: `_IDX_0_PH_ORD` is `entry 0 phandle ordinal`.
fn tail_words(tail: &str) -> String {
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"_IDX_(\d+)|_VAL_(\w+?)(?:_EXISTS)?$|_([A-Z]+)").unwrap());
    let mut words = Vec::new();
    let mut last = 0;
    for c in PART.captures_iter(tail) {
        let m = c.get(0).unwrap();
        if m.start() > last {
            words.push(tail[last..m.start()].trim_matches('_').to_string());
        }
        last = m.end();
        words.push(if let Some(n) = c.get(1) {
            format!("entry {}", n.as_str())
        } else if let Some(v) = c.get(2) {
            format!("cell {}", v.as_str())
        } else {
            match &c[3] {
                "PH" => "phandle".into(),
                "ORD" => "ordinal".into(),
                "EXISTS" => "exists".into(),
                "LEN" => "length".into(),
                other => other.to_lowercase(),
            }
        });
    }
    if last < tail.len() {
        words.push(tail[last..].trim_matches('_').to_string());
    }
    words.join(" ")
}

/// The node a `/aliases` or `/chosen` entry (by its identifier form) points at.
fn target<'a>(doc: &'a Doc, holder: &str, id: &str) -> Option<&'a Node> {
    let p = doc
        .find_path(holder)?
        .props
        .iter()
        .find(|p| ident(&p.name) == ident(id))?;
    match p.refs().first() {
        Some(r) => crate::binding::target(doc, r),
        None => doc.find_path(p.strs().next()?),
    }
}

/// The sources the checks look at.
struct Sources<'a> {
    ctx: &'a Context,
    doc: &'a Doc,
    index: Option<&'a Index>,
    kconfig: Option<&'a kconfig::Index>,
    /// [`Sources::driver`] by node path: each is a scan of every compiled source.
    drivers: RefCell<HashMap<String, (Check, Option<Fix>)>>,
    /// Overlays from the build and from the log's `Found devicetree overlay` lines.
    overlays: Vec<PathBuf>,
    overlay: Option<PathBuf>,
}

impl Sources<'_> {
    /// Explains an error naming `sym` (`__device_dts_ord_...` or `DT_...`).
    fn symbol(&self, sym: &str, line: usize, raw: Vec<String>, used_at: Option<Loc>) -> Explained {
        let ctx = self.ctx;
        let (device, name) = match sym.strip_prefix("__device_dts_ord_") {
            Some(r) => (true, r),
            None => (false, sym),
        };
        let m = match name.parse::<u32>() {
            Ok(n) => Some(Macro {
                name: Name::Ord(n),
                path: ctx.ords.get(&n).cloned(),
                prop: None,
                tail: String::new(),
            }),
            Err(_) => Macro::decode(
                name.strip_prefix("DT_").unwrap_or(name),
                self.doc,
                &ctx.ords,
            ),
        };
        let mut e = Explained {
            line,
            raw,
            symbol: sym.to_string(),
            meaning: String::new(),
            node: None,
            labels: Vec::new(),
            prop: None,
            used_at,
            checks: Vec::new(),
            fix: None,
            severity: None,
            pin: None,
        };
        let Some(m) = m else {
            e.meaning = format!("not a devicetree macro {} can decode", crate::NAME);
            return e;
        };
        let head = match &m.name {
            Name::Ord(n) => format!("dependency ordinal {n}"),
            Name::Path => format!("node {}", m.path.as_deref().unwrap_or("/")),
            Name::Label(l) => format!("node label {l}"),
            Name::Alias(a) => format!("alias {}", a.replace('_', "-")),
            Name::Chosen(c) => format!("chosen {}", chosen_name(c)),
            Name::Inst(n, c) if c == "DT_DRV_COMPAT" => format!("instance {n} of DT_DRV_COMPAT"),
            Name::Inst(n, c) => format!("instance {n} of compatible {}", self.compat(c)),
        };
        let tail = tail_words(&m.tail);
        let mut words = vec![head.clone()];
        words.extend(m.prop.as_ref().map(|p| format!("property {p}")));
        // A device symbol ends in an ordinal: say whose device it is instead.
        let target = tail.strip_suffix("phandle ordinal").map(str::trim);
        e.meaning = match (device, &m.prop, target) {
            (true, Some(p), Some(entry)) => {
                let entry = format!(" {entry}").trim_end().to_string();
                let who = head.strip_prefix("node ").unwrap_or(&head);
                format!("device object of the node that {who}'s {p}{entry} points to")
            }
            (true, ..) if matches!(tail.as_str(), "" | "ordinal") => {
                format!("device object of {}", words.join(", "))
            }
            _ => {
                words.push(tail);
                words.retain(|w| !w.is_empty());
                let device = if device { "device object of " } else { "" };
                format!("{device}{}", words.join(", "))
            }
        };
        e.node = m.path.clone();
        e.prop = m.prop.clone();
        let node = m.path.as_deref().and_then(|p| self.doc.find_path(p));

        // How the code reaches the node: the macro's own name, or the one in the code line.
        let via = match &m.name {
            Name::Label(l) => Some(("label", l.clone())),
            Name::Alias(a) => Some(("alias", a.clone())),
            Name::Chosen(c) => Some(("chosen", c.clone())),
            Name::Ord(_) => e
                .used_at
                .as_ref()
                .and_then(|u| code_name(u.text.as_deref()?)),
            _ => None,
        };
        // Without the build's tree there is nothing to check the names against.
        let known = !self.doc.nodes.is_empty();
        if let Some((kind, name)) = via.filter(|_| known) {
            self.name_check(kind, &name, &mut e);
        }
        if let (Name::Path, None, true) = (&m.name, node, known) {
            let path = m.path.as_deref().unwrap_or("/");
            e.checks.push(Check {
                ok: false,
                what: format!("no node {path} in this build"),
                at: None,
            });
            // Its siblings with a like name, as C names them.
            let (parent, last) = path.rsplit_once('/').unwrap_or(("", path));
            let siblings = self
                .doc
                .find_path(if parent.is_empty() { "/" } else { parent });
            let names: Vec<String> = siblings.map_or(Vec::new(), |p| {
                p.children.iter().map(|c| ident(&c.name)).collect()
            });
            let like = similar(last, names.iter().map(String::as_str));
            if !like.is_empty() {
                e.fix = e.used_at.clone().map(|at| Fix {
                    what: format!("use an existing node ({})", like.join(", ")),
                    at,
                });
            }
        }
        if let (Name::Inst(n, id), true) = (&m.name, known) {
            match id.as_str() {
                "DT_DRV_COMPAT" => {
                    e.checks.push(Check {
                        ok: false,
                        what: "DT_DRV_COMPAT is not defined before this DT_INST macro".into(),
                        at: None,
                    });
                    e.fix = e.used_at.clone().map(|at| Fix {
                        what:
                            "add `#define DT_DRV_COMPAT <compatible>` above it, the compatible in \
                               lower case with _ for , and -"
                                .into(),
                        at,
                    });
                }
                _ => self.compat_check(id, *n, &mut e),
            }
        }
        let Some(node) = node else { return e };
        e.labels = node.labels.clone();
        self.status_check(node, &mut e);
        self.shape_check(node, &m, &mut e);
        if let Some(p) = &m.prop {
            self.prop_check(node, p, &mut e);
        }
        if device && m.prop.is_none() {
            self.driver_check(node, &mut e);
        }
        e
    }

    /// Is the label, alias or chosen entry `name` (identifier form) defined?
    fn name_check(&self, kind: &str, name: &str, e: &mut Explained) {
        let doc = self.doc;
        let (shown, found, origin) = match kind {
            "label" => {
                let n = doc.find_label(name);
                (
                    name.to_string(),
                    n.map(|n| n.path.clone()),
                    n.and_then(|n| n.origin.as_ref()),
                )
            }
            _ => {
                let holder = if kind == "alias" {
                    "/aliases"
                } else {
                    "/chosen"
                };
                let p = doc
                    .find_path(holder)
                    .and_then(|h| h.props.iter().find(|p| ident(&p.name) == ident(name)));
                let shown = match (p, kind) {
                    (Some(p), _) => p.name.clone(),
                    (None, "alias") => name.replace('_', "-"),
                    (None, _) => chosen_name(name),
                };
                let value = p.map(|p| p.raw.trim().to_string());
                (shown, value, p.and_then(|p| p.origin.as_ref()))
            }
        };
        if let Some(value) = found {
            e.checks.push(Check {
                ok: true,
                what: match kind {
                    "label" => format!("label {shown} on {value}"),
                    _ => format!("{kind} {shown} = {value}"),
                },
                at: origin.map(|o| self.ctx.origin(o)),
            });
            return;
        }
        let deleted = match kind {
            "label" => self.deleted("/delete-node/", &format!("&{name}")),
            "alias" => self.deleted_prop("/aliases", &[], &shown),
            _ => self.deleted_prop("/chosen", &[], &shown),
        };
        let what = match kind {
            "label" => format!("no node has label {shown}"),
            _ => format!("{kind} {shown} is not set"),
        };
        if let Some(d) = deleted {
            e.checks.push(Check {
                ok: false,
                what: format!("{what}: deleted in an overlay"),
                at: Some(d.clone()),
            });
            e.fix = Some(Fix {
                what: "remove this line".into(),
                at: d,
            });
            return;
        }
        e.checks.push(Check {
            ok: false,
            what,
            at: None,
        });
        let fix = if kind == "label" {
            let like = similar(name, self.ctx.labels.iter().map(String::as_str));
            let case = (self.ctx.labels.iter()).find(|l| l.eq_ignore_ascii_case(name));
            e.used_at.clone().map(|at| Fix {
                what: if let Some(l) = case {
                    format!("use {l}: labels are case sensitive")
                } else if like.is_empty() {
                    format!("name an existing node label, or add `{name}:` to a node in an overlay")
                } else {
                    format!(
                        "use an existing label ({}), or add `{name}:` to a node in an overlay",
                        like.join(", ")
                    )
                },
                at,
            })
        } else {
            let holder = if kind == "alias" { "aliases" } else { "chosen" };
            self.overlay_end().map(|at| Fix {
                what: format!("add `/ {{ {holder} {{ {shown} = &<node>; }}; }};`"),
                at,
            })
        };
        e.fix = e.fix.take().or(fix);
    }

    fn status_check(&self, node: &Node, e: &mut Explained) {
        let status = node.prop("status");
        let value = status.and_then(|p| p.strs().next()).unwrap_or("okay");
        let ok = matches!(value, "okay" | "ok");
        let at = status
            .and_then(|p| p.origin.as_ref())
            .map(|o| self.ctx.origin(o));
        e.checks.push(Check {
            ok,
            what: format!(
                "status \"{value}\"{}",
                if status.is_none() {
                    " (no status property)"
                } else {
                    ""
                }
            ),
            at: at.clone(),
        });
        if ok || e.fix.is_some() {
            return;
        }
        e.fix = match at {
            Some(at) if self.overlays.contains(&at.file) => Some(Fix {
                what: "set status = \"okay\"".into(),
                at,
            }),
            _ => self.overlay_end().map(|at| Fix {
                what: format!("add `{} {{ status = \"okay\"; }};`", node.reference()),
                at,
            }),
        };
    }

    fn prop_check(&self, node: &Node, prop: &str, e: &mut Explained) {
        if let Some(p) = node.props.iter().find(|p| p.name == prop) {
            e.checks.push(Check {
                ok: true,
                what: format!("property {prop} is set"),
                at: p.origin.as_ref().map(|o| self.ctx.origin(o)),
            });
            return;
        }
        if let Some(d) = self.deleted_prop(&node.path, &node.labels, prop) {
            e.checks.push(Check {
                ok: false,
                what: format!("property {prop} deleted in an overlay"),
                at: Some(d.clone()),
            });
            e.fix = e.fix.take().or(Some(Fix {
                what: "remove this line".into(),
                at: d,
            }));
            return;
        }
        let like = similar(prop, node.props.iter().map(|p| p.name.as_str()));
        e.checks.push(Check {
            ok: false,
            what: format!(
                "{} has no property {prop}{}",
                node.reference(),
                match like.is_empty() {
                    true => String::new(),
                    false => format!(" (it has {})", like.join(", ")),
                }
            ),
            at: None,
        });
        // `current-speed` in C reads as `current - speed`.
        let text = e.used_at.as_ref().and_then(|u| u.text.clone());
        let dashed = (node.props.iter().map(|p| &p.name)).find(|n| {
            n.starts_with(&format!("{prop}-"))
                && text.as_ref().is_some_and(|t| t.contains(n.as_str()))
        });
        let what = match dashed {
            Some(n) => format!("write {}: in C, the - of a property name is _", ident(n)),
            None => format!(
                "name a property the node has, or set `{prop}` in `{} {{ }}` in an overlay",
                node.reference()
            ),
        };
        let fix = e.used_at.clone().map(|at| Fix { what, at });
        e.fix = e.fix.take().or(fix);
    }

    /// What a macro's tail reads that `node` lacks: reg, interrupts, a pinctrl state, or an entry
    /// past the end of a property.
    fn shape_check(&self, node: &Node, m: &Macro, e: &mut Explained) {
        static IDX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^_IDX_(\d+)").unwrap());
        static PINCTRL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^_PINCTRL_NAME_(\w+?)_IDX_").unwrap());
        let r = node.reference();
        let (what, fix) = if let Some(p) = &m.prop {
            let count = node.prop(p).map_or(0, |p| p.refs().len());
            let n: Option<usize> = IDX.captures(&m.tail).and_then(|c| c[1].parse().ok());
            match n {
                Some(n) if count > 0 && n >= count => (
                    format!(
                        "{p} has {count} entr{}, so entry {n} does not exist",
                        if count == 1 { "y" } else { "ies" }
                    ),
                    format!("use an entry below {count}"),
                ),
                _ => return,
            }
        } else if m.tail.starts_with("_REG_") && node.prop("reg").is_none() {
            (format!("{r} has no reg"), "name a node that has reg".into())
        } else if m.tail.starts_with("_IRQ_")
            && node.prop("interrupts").is_none()
            && node.prop("interrupts-extended").is_none()
        {
            (
                format!("{r} has no interrupts"),
                format!(
                    "name a node that has interrupts, or set them in `{r} {{ }}` in an overlay"
                ),
            )
        } else if let Some(c) = PINCTRL.captures(&m.tail) {
            let names: Vec<&str> = node
                .prop("pinctrl-names")
                .map_or(Vec::new(), |p| p.strs().collect());
            if names.iter().any(|n| ident(n) == c[1]) {
                return;
            }
            (
                format!(
                    "{r} has no pinctrl state {} (it has {})",
                    &c[1],
                    names.join(", ")
                ),
                format!(
                    "use a state {r} has, or add `{}` to its pinctrl-names",
                    &c[1]
                ),
            )
        } else {
            return;
        };
        e.checks.push(Check {
            ok: false,
            what,
            at: None,
        });
        let fix = e.used_at.clone().map(|at| Fix { what: fix, at });
        e.fix = e.fix.take().or(fix);
    }

    /// A compatible from its identifier form, as the build writes it.
    fn compat(&self, id: &str) -> String {
        (self.doc.walk().flat_map(|n| n.compatibles()))
            .find(|c| ident(c) == id)
            .map_or(id.to_string(), str::to_string)
    }

    /// Whether instance `inst` of compatible `id` (identifier form) has an okay node, and when it
    /// has none, why.
    fn compat_check(&self, id: &str, inst: u32, e: &mut Explained) {
        let compat = self.compat(id);
        let nodes: Vec<&Node> = (self.doc.walk())
            .filter(|n| n.compatibles().any(|c| ident(c) == id))
            .collect();
        let okay: Vec<&Node> = (nodes.iter().copied())
            .filter(|n| {
                n.prop("status")
                    .and_then(|p| p.strs().next())
                    .is_none_or(|s| matches!(s, "okay" | "ok"))
            })
            .collect();
        let refs: Vec<String> = okay.iter().map(|n| n.reference()).collect();
        if okay.len() > inst as usize {
            e.checks.push(Check {
                ok: true,
                what: format!("okay nodes with compatible {compat}: {}", refs.join(", ")),
                at: None,
            });
            return;
        }
        if nodes.is_empty() {
            let mut all: Vec<String> = (self.doc.walk().flat_map(|n| n.compatibles()))
                .map(ident)
                .collect();
            all.sort();
            all.dedup();
            // Compatibles share vendor and family words, so the longest shared start decides.
            let common = |c: &str| {
                c.chars()
                    .zip(id.chars())
                    .take_while(|(a, b)| a == b)
                    .count()
            };
            let best = all.iter().map(|c| common(c)).max().unwrap_or(0);
            let like: Vec<&str> = (all.iter())
                .filter(|c| best > id.len() / 2 && common(c) == best)
                .map(String::as_str)
                .take(6)
                .collect();
            e.checks.push(Check {
                ok: false,
                what: format!("no node has compatible {compat}"),
                at: None,
            });
            e.fix = e.used_at.clone().map(|at| Fix {
                what: match like.is_empty() {
                    true => "name a compatible a node of this board has".into(),
                    false => format!("use an existing compatible ({})", like.join(", ")),
                },
                at,
            });
            return;
        }
        if okay.is_empty() {
            e.checks.push(Check {
                ok: false,
                what: format!("no okay node has compatible {compat}"),
                at: None,
            });
            e.node = Some(nodes[0].path.clone());
            e.labels = nodes[0].labels.clone();
            self.status_check(nodes[0], e);
            return;
        }
        let n = okay.len();
        e.checks.push(Check {
            ok: false,
            what: format!(
                "{n} okay node{} {} compatible {compat} ({}), so instance {inst} does not exist",
                if n == 1 { "" } else { "s" },
                if n == 1 { "has" } else { "have" },
                refs.join(", ")
            ),
            at: None,
        });
        e.fix = e.used_at.clone().map(|at| Fix {
            what: format!("use an instance below {n}"),
            at,
        });
    }

    /// Explains a C mistake that keeps a devicetree macro from expanding: its header not included,
    /// a devicetree name with `@` in C, a C macro passed as a devicetree name, or
    /// `DEVICE_DT_GET_ONE` of a compatible no okay node has. `after` is the log from the error on.
    fn cause(
        &self,
        c: &regex::Captures,
        line: usize,
        raw: Vec<String>,
        used_at: Option<Loc>,
        after: &[String],
    ) -> Option<Explained> {
        let text = used_at
            .as_ref()
            .and_then(|u| u.text.clone())
            .unwrap_or_default();
        let mut e = Explained {
            line,
            raw,
            symbol: String::new(),
            meaning: String::new(),
            node: None,
            labels: Vec::new(),
            prop: None,
            used_at: used_at.clone(),
            checks: Vec::new(),
            fix: None,
            severity: None,
            pin: None,
        };
        let fail = |what: String, at: Option<Loc>| Check {
            ok: false,
            what,
            at,
        };
        // A name the build generates, not one of the API's macros, is undeclared for another reason.
        let api = |n: &&str| {
            *n != "DT_N"
                && !["DT_N_", "DT_CHOSEN_", "DT_COMPAT_", "__"]
                    .iter()
                    .any(|p| n.starts_with(p))
        };
        if let Some(name) = c.get(2).or(c.get(3)).map(|m| m.as_str()) {
            let name = Some(name).filter(api)?;
            const HEADERS: [(&str, &str); 8] = [
                ("DEVICE_DT_", "zephyr/device.h"),
                ("GPIO_DT_", "zephyr/drivers/gpio.h"),
                ("SPI_DT_", "zephyr/drivers/spi.h"),
                ("I2C_DT_", "zephyr/drivers/i2c.h"),
                ("PWM_DT_", "zephyr/drivers/pwm.h"),
                ("ADC_DT_", "zephyr/drivers/adc.h"),
                ("PINCTRL_DT_", "zephyr/drivers/pinctrl.h"),
                ("DT_", "zephyr/devicetree.h"),
            ];
            let (_, header) = HEADERS.iter().find(|(p, _)| name.starts_with(p))?;
            let file = used_at?.file;
            let shown = file.file_name().unwrap_or_default().to_string_lossy();
            e.symbol = name.into();
            e.meaning = format!("{name} is not defined here: its header is not included");
            e.checks
                .push(fail(format!("{shown} does not include <{header}>"), None));
            e.fix = Some(Fix {
                what: format!("add #include <{header}>"),
                at: Loc::read(&file, 1),
            });
            return Some(e);
        }
        let msg = &c[1];
        if msg.starts_with("stray") {
            static AT: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"([A-Za-z_][\w,.+-]*)@(\w+)").unwrap());
            static PATH: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"DT_PATH\(([^)]*)\)").unwrap());
            let m = AT.captures(&text)?;
            let c_name = format!("{}_{}", ident(&m[1]), ident(&m[2]));
            e.symbol = m[0].to_string();
            e.meaning = format!("a node name written as in devicetree source: in C it is {c_name}");
            if let Some(p) = PATH.captures(&text) {
                let parts: Vec<&str> = p[1].split(',').map(str::trim).collect();
                if let Some(n) = self.doc.find_path(&format!("/{}", parts.join("/"))) {
                    e.node = Some(n.path.clone());
                    e.labels = n.labels.clone();
                }
            }
            e.checks.push(fail(
                format!(
                    "@ cannot be part of a C name: devicetree macros write {} as {c_name}",
                    &m[0]
                ),
                None,
            ));
            e.fix = used_at.map(|at| Fix {
                what: format!("write {c_name}"),
                at,
            });
            return Some(e);
        }
        if msg.starts_with("pasting") {
            static ARG: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"DT_(NODELABEL|ALIAS|CHOSEN|INST)\(\s*(?:\d+\s*,\s*)?([A-Za-z_]\w*)")
                    .unwrap()
            });
            static DEFINE: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^\s*\d+ \| #define (\w+)\b").unwrap());
            static LOC: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^(\S.*?):(\d+):\d+: ").unwrap());
            let m = ARG.captures(&text)?;
            let arg = m[2].to_string();
            // Where the C macro is defined: gcc quotes its #define in a later error.
            let def = after.windows(2).find_map(|w| {
                (DEFINE.captures(&w[1])?[1] == arg).then_some(())?;
                let l = LOC.captures(&w[0])?;
                Some(Loc::read(Path::new(&l[1]), l[2].parse().ok()?))
            });
            e.symbol = arg.clone();
            e.meaning = format!(
                "{arg} is a C macro, so it expanded before DT_{} could read it",
                &m[1]
            );
            e.checks.push(fail(format!("{arg} is a C macro"), def));
            let lower = arg.to_lowercase();
            let label = (&m[1] == "NODELABEL")
                .then(|| self.doc.find_label(&lower))
                .flatten();
            if let Some(n) = label {
                e.node = Some(n.path.clone());
                e.labels = n.labels.clone();
            }
            e.fix = used_at.map(|at| Fix {
                what: match label {
                    Some(_) => format!("use the label {lower}"),
                    None => "use a devicetree name that no C macro has".into(),
                },
                at,
            });
            return Some(e);
        }
        // A failed BUILD_ASSERT: only the one in DEVICE_DT_GET_ONE is a devicetree one.
        static ONE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"DEVICE_DT_GET_ONE\(\s*(\w+)\s*\)").unwrap());
        let id = e
            .raw
            .iter()
            .find_map(|l| Some(ONE.captures(l)?[1].to_string()))?;
        e.symbol = format!("DEVICE_DT_GET_ONE({id})");
        e.meaning = format!("no okay node has compatible {}", self.compat(&id));
        self.compat_check(&id, 0, &mut e);
        Some(e)
    }

    fn driver_check(&self, node: &Node, e: &mut Explained) {
        let Some(index) = self.index else { return };
        let mut drivers = self.drivers.borrow_mut();
        let (check, fix) = (drivers.entry(node.path.clone()))
            .or_insert_with(|| self.driver(index, node))
            .clone();
        e.checks.push(check);
        e.fix = e.fix.take().or(fix);
    }

    /// Whether a driver for `node` is built, and the setting that builds it when one is not.
    fn driver(&self, index: &Index, node: &Node) -> (Check, Option<Fix>) {
        let drivers: Vec<(PathBuf, bool)> = index
            .uses(self.doc, &self.ctx.dts, node)
            .into_iter()
            .filter_map(|u| match u.how {
                How::Driver { built } => Some((u.file, built)),
                _ => None,
            })
            .collect();
        let name = |f: &Path| {
            f.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let check = |ok, what| Check { ok, what, at: None };
        if let Some((f, _)) = drivers.iter().find(|(_, built)| *built) {
            return (check(true, format!("driver {} built", name(f))), None);
        }
        if drivers.is_empty() {
            let compat: Vec<&str> = node.compatibles().collect();
            let what = match compat.is_empty() {
                true => "no compatible, so no driver".into(),
                false => format!("no driver defines DT_DRV_COMPAT for {}", compat.join(", ")),
            };
            let at = (node.prop("compatible").and_then(|p| p.origin.as_ref()))
                .map(|o| self.ctx.origin(o));
            let fix = at.map(|at| Fix {
                what: "check this compatible: no driver in this build handles it".into(),
                at,
            });
            return (check(false, what), fix);
        }
        let needs = (self.kconfig).map_or(Vec::new(), |k| driver_settings(k, self.doc, node));
        let what = format!(
            "driver not built: {}",
            drivers
                .iter()
                .map(|(f, _)| name(f))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let conf = (self.ctx.conf.clone())
            .or_else(|| self.ctx.app_dir.as_ref().map(|d| d.join("prj.conf")));
        let fix = conf.filter(|_| !needs.is_empty()).map(|f| {
            // A line of the fragment that turns a needed symbol off is the one to change.
            let text = fs::read_to_string(&f).unwrap_or_default();
            let off = text.lines().enumerate().find_map(|(i, l)| {
                let set = needs.iter().flat_map(|n| n.split(' '));
                set.filter_map(|s| s.strip_suffix("=y"))
                    .find(|s| {
                        [format!("{s}=n"), format!("# {s} is not set")]
                            .contains(&l.trim().to_string())
                    })
                    .map(|s| (i + 1, s))
            });
            match off {
                Some((line, s)) => Fix {
                    what: format!("set {s}=y"),
                    at: Loc::read(&f, line),
                },
                None => Fix {
                    what: format!("add {} to {}", needs.join(" or "), name(&f)),
                    at: Loc::end(&f),
                },
            }
        });
        (check(false, what), fix)
    }

    /// Explains an edtlib error printed while CMake configures.
    fn configure(&self, msg: &str, line: usize, raw: String) -> Explained {
        static NODE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?:<Node | on )(/\S*?)(?: in |>|$)").unwrap());
        static AT: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"([^\s'<>(]+\.(?:dts|dtsi|overlay|pre)):(\d+)").unwrap());
        static REQUIRED: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^'([^']+)' is marked as required").unwrap());
        static EXPECTED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"expected property '([^']+)' .* to be assigned with '(.+)', not").unwrap()
        });
        static LABEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"undefined node label '([^']+)'").unwrap());

        let at = AT
            .captures(msg)
            .map(|c| Loc::read(Path::new(&c[1]), c[2].parse().unwrap_or(0)));
        let labels = at
            .as_ref()
            .and_then(|a| a.text.as_deref())
            .map(defined_labels)
            .unwrap_or_default();
        let mut e = Explained {
            line,
            raw: vec![raw],
            symbol: "devicetree error".into(),
            meaning: msg.to_string(),
            node: NODE.captures(msg).map(|c| c[1].to_string()),
            labels,
            prop: None,
            used_at: None,
            checks: Vec::new(),
            fix: None,
            severity: None,
            pin: None,
        };
        let target = match (e.labels.first(), &e.node) {
            (Some(l), _) => format!("&{l}"),
            (None, Some(p)) => format!("&{{{p}}}"),
            (None, None) => "the node".into(),
        };

        if let Some(c) = REQUIRED.captures(msg) {
            let prop = c[1].to_string();
            let path = e.node.as_deref().unwrap_or_default();
            if let Some(d) = self.deleted_prop(path, &e.labels, &prop) {
                e.checks.push(Check {
                    ok: false,
                    what: format!("required property {prop} deleted in an overlay"),
                    at: Some(d.clone()),
                });
                e.fix = Some(Fix {
                    what: "remove this line".into(),
                    at: d,
                });
            } else {
                e.checks.push(Check {
                    ok: false,
                    what: format!("required property {prop} is not set"),
                    at: at.clone(),
                });
                e.fix = self.overlay_end().or(at).map(|at| Fix {
                    what: format!("set `{prop}` in `{target} {{ }}`"),
                    at,
                });
            }
            e.prop = Some(prop);
            e.meaning = "a property the node's binding requires is missing".into();
        } else if let Some(c) = LABEL.captures(msg) {
            let label = &c[1];
            e.meaning = format!("a reference to label {label}, which no node has");
            let like = similar(label, self.ctx.labels.iter().map(String::as_str));
            e.checks.push(Check {
                ok: false,
                what: format!("no node has label {label}"),
                at: at.clone(),
            });
            e.labels.clear();
            e.fix = at.map(|at| Fix {
                what: match like.is_empty() {
                    true => format!("reference an existing label instead of &{label}"),
                    false => format!("use an existing label: {}", like.join(", ")),
                },
                at,
            });
        } else if let Some(c) = EXPECTED.captures(msg) {
            e.checks.push(Check {
                ok: false,
                what: format!("property {} has the wrong type", &c[1]),
                at: at.clone(),
            });
            e.prop = Some(c[1].to_string());
            e.meaning = "a property value of a type its binding does not allow".into();
            e.fix = at.map(|at| Fix {
                what: format!("write it as `{}`", &c[2]),
                at,
            });
        } else if let Some(at) = at {
            e.fix = Some(Fix {
                what: "change this line as the message says".into(),
                at,
            });
        }
        e
    }

    /// The overlay line holding `<what> <name>;`, e.g. `/delete-property/ led0;`.
    fn deleted(&self, what: &str, name: &str) -> Option<Loc> {
        self.overlays.iter().find_map(|f| {
            let text = fs::read_to_string(f).ok()?;
            let i = text.lines().position(|l| {
                l.trim()
                    .strip_prefix(what)
                    .is_some_and(|r| r.trim().trim_end_matches(';').trim() == name)
            })?;
            Some(Loc::read(f, i + 1))
        })
    }

    /// The overlay line holding `/delete-property/ <name>;` in a block of the node at `path`,
    /// which `labels` also name.
    fn deleted_prop(&self, path: &str, labels: &[String], name: &str) -> Option<Loc> {
        self.overlays.iter().find_map(|f| {
            let text = fs::read_to_string(f).ok()?;
            let doc = source::parse(&text);
            let block = doc.nodes.iter().find_map(|top| {
                // The path a top block stands for, as `Built::layers` reads it.
                let base = match top.path.strip_prefix('&') {
                    Some(r) if r.starts_with('{') => r.trim_matches(['{', '}']).to_string(),
                    Some(l) if labels.iter().any(|x| x == l) => path.to_string(),
                    Some(l) => self.doc.find_label(l)?.path.clone(),
                    None => top.path.clone(),
                };
                let mut stack = vec![top];
                while let Some(n) = stack.pop() {
                    stack.extend(&n.children);
                    let full = format!("{base}{}", &n.path[top.path.len()..]).replace("//", "/");
                    if full == path && n.deleted.iter().any(|d| d == name) {
                        return Some(n);
                    }
                }
                None
            })?;
            let i = (block.row..=block.end_row).find(|&i| {
                let in_child = block.children.iter().any(|c| c.row <= i && i <= c.end_row);
                !in_child
                    && text.lines().nth(i).is_some_and(|l| {
                        l.trim()
                            .strip_prefix("/delete-property/")
                            .is_some_and(|r| r.trim().trim_end_matches(';').trim() == name)
                    })
            })?;
            Some(Loc::read(f, i + 1))
        })
    }

    /// The end of the overlay a new block goes into.
    fn overlay_end(&self) -> Option<Loc> {
        self.overlay.as_deref().map(Loc::end)
    }
}

impl Loc {
    /// `file` (made absolute-clean) at `line`, with the line's text when the file can be read.
    pub(crate) fn read(file: &Path, line: usize) -> Loc {
        let file = normalize(file);
        let text = fs::read_to_string(&file).ok().and_then(|t| {
            t.lines()
                .nth(line.saturating_sub(1))
                .map(|l| l.trim().to_string())
        });
        Loc { file, line, text }
    }

    /// The last line of `file`, where a new block goes; line 1 when the file is missing or empty.
    fn end(file: &Path) -> Loc {
        let n = fs::read_to_string(file).map_or(0, |t| t.lines().count());
        Loc::read(file, n.max(1))
    }
}

/// `path` with `.` and `..` resolved without touching the file system.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// A chosen name from its identifier form: `zephyr_shell_uart` is `zephyr,shell-uart`.
fn chosen_name(id: &str) -> String {
    match id.strip_prefix("zephyr_") {
        Some(r) => format!("zephyr,{}", r.replace('_', "-")),
        None => id.replace('_', "-"),
    }
}

/// The `DT_CHOSEN(x)`, `DT_ALIAS(x)` or `DT_NODELABEL(x)` a line of code names first.
fn code_name(code: &str) -> Option<(&'static str, String)> {
    static NAMED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"DT_(CHOSEN|ALIAS|NODELABEL)\(\s*(\w+)\s*\)").unwrap());
    let c = NAMED.captures(code)?;
    let kind = match &c[1] {
        "CHOSEN" => "chosen",
        "ALIAS" => "alias",
        _ => "label",
    };
    Some((kind, c[2].to_string()))
}

/// Labels defined in devicetree source text (`label: node {`), in order.
fn defined_labels(text: &str) -> Vec<String> {
    static DEF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"([A-Za-z_][A-Za-z0-9_]*):\s*(?:[A-Za-z_][A-Za-z0-9_]*:\s*)*[A-Za-z0-9_,.+@-]+\s*\{",
        )
        .unwrap()
    });
    static ONE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([A-Za-z_][A-Za-z0-9_]*):").unwrap());
    let mut out: Vec<String> = Vec::new();
    for m in DEF.find_iter(text) {
        for c in ONE.captures_iter(m.as_str()) {
            if !out.iter().any(|l| *l == c[1]) {
                out.push(c[1].to_string());
            }
        }
    }
    out
}

/// Up to six of `among` that look like `name`: the same stem without trailing digits (`i2c9`,
/// `i2c1`), else a shared word (`max-speed`, `current-speed`).
fn similar<'a>(name: &str, among: impl Iterator<Item = &'a str> + Clone) -> Vec<&'a str> {
    let stem = |s: &str| {
        ident(s)
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .to_string()
    };
    let words = |s: &str| -> Vec<String> {
        ident(s)
            .split('_')
            .map(|w| w.trim_end_matches(|c: char| c.is_ascii_digit()).to_string())
            .filter(|w| w.len() >= 3)
            .collect()
    };
    let mine = stem(name);
    let same: Vec<&str> = among
        .clone()
        .filter(|c| *c != name && stem(c) == mine)
        .take(6)
        .collect();
    if !same.is_empty() {
        return same;
    }
    let mine = words(name);
    among
        .filter(|c| *c != name && words(c).iter().any(|w| mine.contains(w)))
        .take(6)
        .collect()
}

/// The `CONFIG_<X>=y` settings that build a driver of `node`, one line per driver that is off,
/// as the Kconfig report gives them: the symbols its chain waits for, else its own when it is
/// not set.
fn driver_settings(k: &kconfig::Index, doc: &Doc, node: &Node) -> Vec<String> {
    let r = k.report(doc, node);
    let mut out = Vec::new();
    for w in &r.why {
        let Why::DriverOff { name, value, unmet } = w else {
            continue;
        };
        let link = (r.links.iter()).find_map(|l| {
            let (s, _) = l.drivers().find(|(s, _)| s.name == *name)?;
            Some((*s, &l.dt_has))
        });
        let chain = link.map_or(Vec::new(), |(s, dt)| k.chain(doc, s, dt));
        let mut set = k.to_set(doc, &chain);
        if set.is_empty() && unmet.is_empty() && matches!(value, Value::NotSet { .. }) {
            set.push(name.clone());
        }
        if !set.is_empty() {
            let set: Vec<String> = set.iter().map(|s| format!("CONFIG_{s}=y")).collect();
            out.push(set.join(" "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/logs");

    /// A fixture log from a real `west build` of a broken sample, its app paths moved under the
    /// fixture directory so the overlays can be read.
    fn log(name: &str) -> String {
        fs::read_to_string(format!("{LOGS}/{name}.log"))
            .unwrap()
            .replace("/ws/apps", &format!("{LOGS}/apps"))
    }

    /// The MP135 `zephyr.dts` fixture with each `(from, to)` applied, as the broken build left it.
    fn ctx(edits: &[(&str, &str)]) -> Context {
        let mut dts = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/zephyr.dts"
        ))
        .unwrap();
        for (from, to) in edits {
            assert!(dts.contains(from), "{from}");
            dts = dts.replace(from, to);
        }
        let doc = source::parse(&dts);
        Context {
            labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
            doc,
            ords: ords(&fs::read_to_string(format!("{LOGS}/devicetree_generated.h")).unwrap()),
            root: PathBuf::from(LOGS),
            ..Context::default()
        }
    }

    fn overlay(app: &str) -> PathBuf {
        PathBuf::from(format!("{LOGS}/apps/{app}/boards/stm32mp135f_dk.overlay"))
    }

    fn failed(e: &Explained) -> Vec<&str> {
        e.checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| c.what.as_str())
            .collect()
    }

    #[test]
    fn macro_names() {
        let ctx = ctx(&[]);
        let d = |m: &str| Macro::decode(m, &ctx.doc, &ctx.ords).unwrap();

        let m = d("N_ALIAS_led0_P_gpios_IDX_0_PH_ORD");
        assert_eq!(m.name, Name::Alias("led0".into()));
        assert_eq!(m.path.as_deref(), Some("/leds/led_1"));
        assert_eq!(m.prop.as_deref(), Some("gpios"));
        assert_eq!(tail_words(&m.tail), "entry 0 phandle ordinal");

        let m = d("N_S_soc_S_serial_40010000_P_current_speed");
        assert_eq!(m.name, Name::Path);
        assert_eq!(m.path.as_deref(), Some("/soc/serial@40010000"));
        assert_eq!(m.prop.as_deref(), Some("current-speed"));
        assert_eq!(m.tail, "");

        let m = d("CHOSEN_zephyr_shell_uart_ORD");
        assert_eq!(m.name, Name::Chosen("zephyr,shell-uart".into()));
        assert_eq!(m.path.as_deref(), Some("/soc/serial@40010000"));

        let m = d("N_NODELABEL_i2c9_EXISTS");
        assert_eq!(
            (m.name, m.path, m.tail),
            (Name::Label("i2c9".into()), None, "_EXISTS".into())
        );

        let m = d("N_S_soc_S_gone_1000_P_max_speed_LEN");
        assert_eq!(m.path.as_deref(), Some("/soc/gone_1000"));
        assert_eq!(m.prop.as_deref(), Some("max-speed"));
        assert_eq!(tail_words(&m.tail), "length");

        assert_eq!(d("N").path.as_deref(), Some("/"));
        assert_eq!(
            d("N_INST_0_st_stm32_uart_P_reg").name,
            Name::Inst(0, "st_stm32_uart".into())
        );
        assert_eq!(tail_words("_IDX_0_VAL_pin"), "entry 0 cell pin");
        assert!(Macro::decode("FOO", &ctx.doc, &ctx.ords).is_none());
    }

    /// The wording of clang, LLVM's linker and gcc in C++ for the same mistakes.
    #[test]
    fn other_toolchains() {
        let ctx = ctx(&[]);
        let found = explain(
            "ld.lld: error: undefined symbol: __device_dts_ord_59\n",
            &ctx,
        );
        assert_eq!(found[0].node.as_deref(), Some("/soc/serial@40010000"));
        for log in [
            "src/main.c:9:16: error: call to undeclared function 'DT_PROP'; ISO C99 and later do not support implicit function declarations",
            "src/main.cpp:9:16: error: 'DT_PROP' was not declared in this scope",
            "src/main.cpp:9:24: error: 'DT_NODELABEL' was not declared in this scope",
        ] {
            let e = &explain(log, &ctx)[0];
            assert!(e.symbol.starts_with("DT_"), "{log}");
            assert_eq!(
                e.fix.as_ref().unwrap().what,
                "add #include <zephyr/devicetree.h>"
            );
        }
        let generated =
            "src/main.cpp:9:16: error: 'DT_N_S_soc_S_gone_P_reg' was not declared in this scope";
        assert!(
            explain(generated, &ctx)[0]
                .checks
                .iter()
                .any(|c| c.what.contains("no node /soc/gone"))
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(
            normalize(Path::new("/ws/zephyr/../apps/./a/b.overlay")),
            PathBuf::from("/ws/apps/a/b.overlay")
        );
        assert_eq!(chosen_name("zephyr_shell_uart"), "zephyr,shell-uart");
        assert_eq!(
            code_name("x = DEVICE_DT_GET(DT_CHOSEN(zephyr_console));"),
            Some(("chosen", "zephyr_console".into()))
        );
        assert_eq!(
            defined_labels("&a { b: c: node@1 { }; };\n/ { x: y = <1>; leds { }; };"),
            ["b", "c"]
        );
        let names = ["i2c1", "i2c5", "i2c1_scl_pd12", "uart4"];
        assert_eq!(similar("i2c9", names.iter().copied()), ["i2c1", "i2c5"]);
        let props = ["current-speed", "reg", "status"];
        assert_eq!(
            similar("max-speed", props.iter().copied()),
            ["current-speed"]
        );
    }

    /// `&uart4 { status = "disabled"; }` in the overlay, and code using `DT_CHOSEN(zephyr_console)`.
    #[test]
    fn device_ordinal_of_disabled_node() {
        let mut ctx = ctx(&[(
            r#"status = "okay";                             /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:166 */"#,
            r#"status = "disabled";                         /* in apps/a-console-off/boards/stm32mp135f_dk.overlay:4 */"#,
        )]);
        ctx.overlays = vec![overlay("a-console-off")];
        let found = explain(&log("a-console-off"), &ctx);
        assert_eq!(found.len(), 1);
        let e = &found[0];
        assert_eq!(e.line, 11);
        assert_eq!(e.symbol, "__device_dts_ord_59");
        assert_eq!(e.meaning, "device object of dependency ordinal 59");
        assert_eq!(e.node.as_deref(), Some("/soc/serial@40010000"));
        assert_eq!(e.labels, ["uart4"]);
        let used = e.used_at.as_ref().unwrap();
        assert!(used.file.ends_with("a-console-off/src/main.c") && used.line == 11);
        assert!(
            used.text
                .as_deref()
                .unwrap()
                .contains("DT_CHOSEN(zephyr_console)")
        );
        assert!(e.raw.len() > 10 && e.raw.last().unwrap().contains("^~~~"));
        assert!(e.checks[0].ok && e.checks[0].what == "chosen zephyr,console = &uart4");
        assert_eq!(failed(e), [r#"status "disabled""#]);
        let fix = e.fix.as_ref().unwrap();
        assert_eq!(fix.what, r#"set status = "okay""#);
        assert_eq!((&fix.at.file, fix.at.line), (&overlay("a-console-off"), 4));
        assert_eq!(fix.at.text.as_deref(), Some(r#"status = "disabled";"#));
    }

    /// `/delete-property/ led0;` in `/aliases`, blinky's `GPIO_DT_SPEC_GET(DT_ALIAS(led0), gpios)`.
    #[test]
    fn deleted_alias() {
        let ctx = ctx(&[(
            "\t\tled0 = &blue_led_1; /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:65 */\n",
            "",
        )]);
        let found = explain(&log("b-no-alias"), &ctx);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].meaning,
            "device object of the node that alias led0's gpios entry 0 points to"
        );
        assert_eq!(
            found[1].meaning,
            "alias led0, property gpios, entry 0 cell pin"
        );
        for e in &found {
            assert_eq!(e.used_at.as_ref().unwrap().line, 21);
            assert_eq!(failed(e), ["alias led0 is not set: deleted in an overlay"]);
            let fix = e.fix.as_ref().unwrap();
            assert_eq!((&fix.at.file, fix.at.line), (&overlay("b-no-alias"), 3));
            assert_eq!(fix.at.text.as_deref(), Some("/delete-property/ led0;"));
        }
    }

    /// `DT_NODELABEL(i2c9)` that no node has, and `DT_PROP(DT_NODELABEL(uart4), max_speed)`.
    #[test]
    fn missing_label_and_property() {
        let found = explain(&log("c-macros"), &ctx(&[]));
        assert_eq!(found.len(), 2);
        let (label, prop) = (&found[0], &found[1]);
        assert_eq!(label.meaning, "device object of node label i2c9");
        assert_eq!(failed(label), ["no node has label i2c9"]);
        let fix = label.fix.as_ref().unwrap();
        assert!(fix.what.contains("i2c1, i2c2"), "{}", fix.what);
        assert_eq!(fix.at.line, 6);

        assert_eq!(prop.symbol, "DT_N_S_soc_S_serial_40010000_P_max_speed");
        assert_eq!(prop.labels, ["uart4"]);
        assert_eq!(prop.prop.as_deref(), Some("max-speed"));
        assert_eq!(prop.used_at.as_ref().unwrap().line, 9);
        assert_eq!(
            failed(prop),
            ["&uart4 has no property max-speed (it has current-speed)"]
        );
        assert_eq!(prop.fix.as_ref().unwrap().at.line, 9);
    }

    /// A driver inside a menu that is off needs the menu turned on, read from Kconfig.
    #[test]
    fn driver_settings_follow_kconfig() {
        let dir = std::env::temp_dir().join(format!("{}-explain-driver", crate::NAME));
        let (src, build) = (dir.join("src"), dir.join("build"));
        for d in ["src", "build/zephyr/kconfig", "build/Kconfig"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        let write = |f: PathBuf, text: &str| fs::write(f, text).unwrap();
        write(
            src.join("Kconfig"),
            "menuconfig SENSOR\n\tbool \"Sensors\"\n\nif SENSOR\nconfig LIS2DH\n\tbool \"LIS2DH\"\n\
             \tdefault y\n\tdepends on DT_HAS_ST_LIS2DH_ENABLED\nendif\n",
        );
        write(
            src.join("CMakeLists.txt"),
            "zephyr_library_sources_ifdef(CONFIG_LIS2DH\n  lis2dh.c)\n",
        );
        let sources = src.join("Kconfig").display().to_string();
        write(build.join("zephyr/kconfig/sources.txt"), &sources);
        let config = "CONFIG_DT_HAS_ST_LIS2DH_ENABLED=y\n# CONFIG_SENSOR is not set\n";
        write(build.join("zephyr/.config"), config);
        write(
            build.join("Kconfig/Kconfig.dts"),
            "config DT_HAS_ST_LIS2DH_ENABLED\n",
        );
        let k = kconfig::Index::new(&build, &dir, None).unwrap();
        let doc = source::parse("/ { a: a { compatible = \"st,lis2dh\"; }; };\n");
        let got = driver_settings(&k, &doc, doc.find_label("a").unwrap());
        assert_eq!(got, ["CONFIG_SENSOR=y"]);
    }

    /// `DT_CHOSEN(zephyr_camera)` the board does not set, `DT_PHANDLE(uart4, dmas)` it lacks.
    #[test]
    fn missing_chosen_and_phandle() {
        let mut ctx = ctx(&[]);
        ctx.overlay = Some(overlay("c2-chosen"));
        // A deletion in another node's block has nothing to do with uart4.
        let dir = std::env::temp_dir().join(format!("{}-explain-spi1", crate::NAME));
        fs::create_dir_all(&dir).unwrap();
        let spi1 = dir.join("spi1.overlay");
        fs::write(&spi1, "&spi1 {\n\t/delete-property/ dmas;\n};\n").unwrap();
        ctx.overlays = vec![spi1];
        let found = explain(&log("c2-chosen"), &ctx);
        assert_eq!(found.len(), 2);
        assert_eq!(failed(&found[0]), ["chosen zephyr,camera is not set"]);
        let fix = found[0].fix.as_ref().unwrap();
        assert_eq!(
            fix.what,
            "add `/ { chosen { zephyr,camera = &<node>; }; };`"
        );
        assert_eq!(fix.at.file, overlay("c2-chosen"));
        assert_eq!(found[1].node.as_deref(), Some("/soc/serial@40010000"));
        assert_eq!(failed(&found[1]), ["&uart4 has no property dmas"]);
    }

    /// A deletion in a child block is not the deletion in uart4's own block.
    #[test]
    fn deleted_prop_skips_child_blocks() {
        let ctx = ctx(&[]);
        let dir = std::env::temp_dir().join(format!("{}-explain-child", crate::NAME));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("child.overlay");
        let text =
            "&uart4 {\n\tc {\n\t\t/delete-property/ dmas;\n\t};\n\t/delete-property/ dmas;\n};\n";
        fs::write(&f, text).unwrap();
        let at = Sources {
            ctx: &ctx,
            doc: &ctx.doc,
            index: None,
            kconfig: None,
            drivers: RefCell::default(),
            overlays: vec![f],
            overlay: None,
        };
        let path = &ctx.doc.find_label("uart4").unwrap().path;
        assert_eq!(at.deleted_prop(path, &[], "dmas").unwrap().line, 5);
    }

    /// The linker form: the RTC node is enabled but its driver is not built.
    #[test]
    fn undefined_reference() {
        let found = explain(&log("g-no-driver"), &ctx(&[]));
        assert_eq!(found.len(), 1);
        let e = &found[0];
        assert_eq!(e.line, 39);
        assert_eq!(e.node.as_deref(), Some("/soc/rtc@5c004000"));
        assert_eq!(e.labels, ["rtc"]);
        assert_eq!(e.used_at.as_ref().unwrap().line, 12);
        assert!(e.checks[0].ok && e.checks[0].what == r#"status "okay""#);
    }

    #[test]
    fn configure_errors() {
        let ctx = ctx(&[]);
        let d = explain(&log("d-no-reg"), &ctx);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].node.as_deref(), Some("/soc/serial@40010000"));
        assert_eq!(d[0].prop.as_deref(), Some("reg"));
        let fix = d[0].fix.as_ref().unwrap();
        assert_eq!((&fix.at.file, fix.at.line), (&overlay("d-no-reg"), 2));
        assert_eq!(fix.at.text.as_deref(), Some("/delete-property/ reg;"));

        let e = explain(&log("e-bad-label"), &ctx);
        assert_eq!(e.len(), 1);
        assert_eq!(failed(&e[0]), ["no node has label uart9"]);
        let fix = e[0].fix.as_ref().unwrap();
        assert_eq!(
            fix.what,
            "use an existing label: uart4, uart5, uart7, uart8"
        );
        assert_eq!((&fix.at.file, fix.at.line), (&overlay("e-bad-label"), 1));

        let f = explain(&log("f-bad-type"), &ctx);
        assert_eq!(f.len(), 1);
        assert!(f[0].raw[0].starts_with("devicetree.dtlib.DTError: expected property"));
        assert_eq!(f[0].node.as_deref(), Some("/soc/serial@40010000"));
        let fix = f[0].fix.as_ref().unwrap();
        assert_eq!(fix.what, "write it as `current-speed = < (number) >;`");
        assert_eq!(fix.at.text.as_deref(), Some(r#"current-speed = "fast";"#));
    }

    /// An open build's log is checked against the project: its tree, and origin comments read
    /// against the workspace the config names, not the Zephyr tree's parent.
    #[test]
    fn project_log_reads_the_configured_workspace() {
        use crate::project::Done;
        let dir = std::env::temp_dir().join(format!(
            "{}-explain-project-{}",
            crate::NAME,
            std::process::id()
        ));
        let (ws, build) = (dir.join("ws"), dir.join("build"));
        for d in [ws.join("boards"), build.join("zephyr")] {
            fs::create_dir_all(d).unwrap();
        }
        let write = |f: PathBuf, text: &str| fs::write(f, text).unwrap();
        write(
            ws.join("boards/b.dts"),
            "/ {\n\tled: led {\n\t\tstatus = \"okay\";\n",
        );
        write(
            build.join("zephyr/zephyr.dts"),
            "/dts-v1/;\n\n/ {\n\tled: led {\n\t\tstatus = \"okay\"; /* in boards/b.dts:3 */\n\t};\n};\n",
        );
        let cache = format!(
            "ZEPHYR_BASE:PATH={}\nAPPLICATION_SOURCE_DIR:PATH={}\n",
            dir.join("z/zephyr").display(),
            dir.join("app").display()
        );
        write(build.join("CMakeCache.txt"), &cache);
        let error = "main.c:3:1: error: '__device_dts_ord_DT_N_NODELABEL_led_ORD' undeclared\n";
        write(build.join("build.log"), error);
        let cfg = crate::config::Zephyr {
            base: None,
            workspace: Some(ws.clone()),
        };
        let mut p = Project::open(&build, None, &cfg).unwrap();
        p.scan();
        p.check_all();
        let found = p.explained.clone().unwrap().unwrap();
        let status = found[0]
            .checks
            .iter()
            .find(|c| c.what.starts_with("status"));
        let at = status.unwrap().at.as_ref().unwrap();
        assert_eq!(at.file, ws.join("boards/b.dts"));
        assert_eq!(at.text.as_deref(), Some("status = \"okay\";"));

        // As the TUI has it: the check leaves the log to the scans, which land later.
        p.check().run(|d| p.take(d));
        assert!(p.explained.is_none());
        let s = p.scan_args().unwrap();
        p.take(Done::Index(s.index()));
        p.take(Done::Kconfig(s.kconfig()));
        assert_eq!(p.explained, Some(Ok(found)));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The driver check needs a real build; the RTC's ordinal is looked up in it.
    #[test]
    fn driver_check_in_real_build() {
        let Some((_, dir)) = crate::build_in("zephyr/build") else {
            return;
        };
        let dir = dir.as_path();
        if !dir.join("compile_commands.json").exists() {
            eprintln!("skipped: no build at {}", dir.display());
            return;
        }
        let ctx = Context::load(dir);
        let Some((ord, _)) = ctx.ords.iter().find(|(_, p)| *p == "/soc/rtc@5c004000") else {
            eprintln!("skipped: no RTC node in {}", dir.display());
            return;
        };
        let log =
            format!("main.c:12:(.text.main+0x20): undefined reference to `__device_dts_ord_{ord}'");
        let found = explain(&log, &ctx);
        assert!(
            found[0].checks.iter().any(|c| c.what.starts_with("driver")),
            "{:#?}",
            found[0].checks
        );
    }
}
