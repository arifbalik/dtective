//! Writes that have no effect and devices that cannot be ready at boot, from what a build left:
//! `build_info.yml` (the board and the overlays applied), the merged tree, and the usage and
//! Kconfig indexes.

use std::fs;
use std::path::{Path, PathBuf};

use crate::build::{Build, Info};
use crate::check::{Check, Edit, Problem, Severity, place, who};
use crate::kconfig::{self, Why};
use crate::source::{Built, Doc, Node, Origin, squash};
use crate::usage;

/// Writes in the application's overlays that a later write replaces, and blocks there that write
/// into a node that is not okay and that the build, by `usage` once it is scanned, does not read,
/// from `built`, the preprocessed tree with every block in build order. `root` is the west
/// workspace origin comments are relative to.
pub fn overrides(
    build: &Build,
    built: &Built,
    root: &Path,
    merged: &Doc,
    usage: Option<&usage::Index>,
) -> Vec<Problem> {
    let Some(info) = Info::read(&build.dir) else {
        return Vec::new();
    };
    let files = info.cmake.devicetree.all(&build.app_dir);
    let canon: Vec<PathBuf> = files.iter().map(|f| canonical(f)).collect();
    // The application overlay a line marker names; by file name for a relative path, as the
    // preprocessor gets a relative EXTRA_DTC_OVERLAY_FILE.
    let which = |f: &Path| match f.is_absolute() {
        true => canon.iter().position(|c| *c == canonical(f)),
        false => files.iter().position(|o| o.file_name() == f.file_name()),
    };
    let show = |f: &Path| match which(f) {
        Some(i) => crate::slashed(shown(&files[i], build)),
        None => crate::slashed(f.strip_prefix(root).unwrap_or(f)),
    };
    // The merged nodes the application's overlays write.
    let mut paths: Vec<&str> = Vec::new();
    for top in &built.doc.nodes {
        if which(&built.at(top.row).file).is_none() {
            continue;
        }
        let mut stack = vec![top];
        while let Some(n) = stack.pop() {
            stack.extend(n.children.iter());
            if let Some(m) = target(merged, &n.path)
                && !paths.contains(&m.path.as_str())
            {
                paths.push(&m.path);
            }
        }
    }
    let mut out = Vec::new();
    for m in paths.iter().filter_map(|p| merged.find_path(p)) {
        let layers = built.layers(merged, &m.path);
        for (k, layer) in layers.iter().enumerate() {
            let Some(i) = which(&layer.file) else {
                continue;
            };
            let at = |line| {
                let file = files[i].strip_prefix(root).unwrap_or(&files[i]);
                Some(Origin {
                    file: file.to_path_buf(),
                    line,
                })
            };
            if !layer.props.is_empty()
                && layer.props.iter().all(|p| p.name != "status")
                && let Some(off) = off(merged, m)
                && !usage.is_some_and(|u| read(u, merged, m))
            {
                out.push(no_effect(
                    "Zephyr",
                    m,
                    off,
                    &show(&layer.file),
                    at(layer.line),
                ));
                continue;
            }
            for p in &layer.props {
                let mut later = layers[k + 1..].iter().flat_map(|l| &l.props);
                let (Some(last), Some(mp)) = (later.rfind(|q| q.name == p.name), m.prop(&p.name))
                else {
                    continue;
                };
                if squash(&last.raw) == squash(&p.raw) {
                    continue;
                }
                let (old, new) = match (p.raw.as_str(), last.raw.as_str()) {
                    ("", new) => (p.name.clone(), new),
                    (old, "") => (format!("{} = {old}", p.name), "an empty value"),
                    (old, new) => (format!("{} = {old}", p.name), new),
                };
                let o = last
                    .origin
                    .as_ref()
                    .expect("Built gives each property its origin");
                let there = format!("{}:{}", show(&o.file), o.line);
                out.push(Problem {
                    severity: Severity::Note,
                    kind: Check::Override,
                    node: m.path.clone(),
                    property: Some(p.name.clone()),
                    message: format!("{old} is replaced by {new} in {there}"),
                    why: "A later write of the same property wins, so this line has no effect."
                        .into(),
                    fix: format!("remove this line, or set the value in {there}"),
                    at: at(p.origin.as_ref().map_or(layer.line, |o| o.line)),
                    row: mp.row,
                    edit: None,
                    chain: Vec::new(),
                });
            }
        }
    }
    out
}

/// The blocks of a kernel board's `.dts` files that write into a node that stays off, from
/// `built`, the preprocessed tree with every block in build order. A `.dtsi` describes a SoC, a
/// module or a family of boards, whose nodes a board enables or leaves off, so its writes are
/// never named. Left alone: a node a `.dts` disables on purpose, a simple framebuffer, which the
/// bootloader enables, and a node under one this check names already.
pub fn kernel_writes(built: &Built, merged: &Doc) -> Vec<Problem> {
    let board =
        |o: Option<&Origin>| o.is_some_and(|o| o.file.extension().is_some_and(|e| e == "dts"));
    let mut out: Vec<Problem> = Vec::new();
    for m in merged
        .walk()
        .filter(|m| m.path != "/" && !m.path.starts_with("/__"))
    {
        let Some(off) = off(merged, m) else { continue };
        let on_purpose = board(off.prop("status").and_then(|p| p.origin.as_ref()));
        let simplefb = m.compatibles().any(|c| c.ends_with("simple-framebuffer"));
        let under = |p: &Problem| m.path.starts_with(&format!("{}/", p.node));
        if on_purpose || simplefb || out.iter().any(under) {
            continue;
        }
        for layer in built.layers(merged, &m.path) {
            let at = Origin {
                file: layer.file,
                line: layer.line,
            };
            let writes = !layer.props.is_empty() && layer.props.iter().all(|p| p.name != "status");
            if !writes || !board(Some(&at)) {
                continue;
            }
            let file = crate::slashed(&at.file);
            out.push(no_effect("The kernel", m, off, &file, Some(at)));
        }
    }
    out
}

/// A block in `file` that writes into `m`, which stays off below `off`, as a note; `maker` makes
/// the devices.
fn no_effect(maker: &str, m: &Node, off: &Node, file: &str, at: Option<Origin>) -> Problem {
    let status = off.status();
    let (message, fix) = match off.path == m.path {
        true => (
            format!("{} is {status}, so this block has no effect", who(m)),
            format!("add `status = \"okay\";` to it, or remove it, in {file}"),
        ),
        false => (
            format!(
                "{} is inside {status} {}, so it has no effect",
                who(m),
                who(off)
            ),
            format!("enable {}, or remove this block, in {file}", who(off)),
        ),
    };
    Problem {
        severity: Severity::Note,
        kind: Check::Override,
        node: m.path.clone(),
        property: None,
        message,
        why: format!(
            "{maker} makes devices only for okay nodes and no later file enables {}, so no driver \
             reads what this block sets.",
            who(off)
        ),
        fix,
        at,
        row: m.row,
        edit: None,
        chain: Vec::new(),
    }
}

/// Why Zephyr skipped an overlay.
enum Skipped {
    /// It has a name this build looks for, but the list was made before it existed.
    Stale,
    /// It is `<name>_<suffix>.overlay` of a name this build looks for.
    Suffix(String),
    /// It starts with the board name but names no target of the board.
    NoTarget,
    /// `app.overlay` or `<board>.overlay` in the configuration directory, next to a board or SoC
    /// overlay.
    App,
}

/// Overlays in the application's `boards/`, `socs/` and configuration directory meant for this
/// board that the build did not read, by Zephyr's lookup (`configuration_files.cmake` and
/// `zephyr_file(CONF_FILES)`): `<board>_<qualifiers>[_<revision>].overlay` or its short form
/// without the SoC, a `_<FILE_SUFFIX>` variant of one, `socs/<qualifiers>.overlay`, and
/// `app.overlay` only when none of those is found. Overlays for other targets of the board, other
/// boards and other revisions, and the others in the configuration directory, are left alone.
pub fn unread(build: &Build, root: &Path) -> Vec<Problem> {
    let Some(info) = Info::read(&build.dir) else {
        return Vec::new();
    };
    let b = &info.cmake.board;
    if b.name.is_empty() {
        return Vec::new();
    }
    let read = info.cmake.devicetree.all(&build.app_dir);
    let canon: Vec<PathBuf> = read.iter().map(|f| canonical(f)).collect();
    let join = |parts: &[&str]| {
        let parts: Vec<&str> = parts.iter().copied().filter(|s| !s.is_empty()).collect();
        parts.join("_")
    };
    let quals = b.qualifiers.replace('/', "_");
    let (soc, rest) = b.qualifiers.split_once('/').unwrap_or((&b.qualifiers, ""));
    let rev = b.revision.replace('.', "_");
    let (full, short) = (
        join(&[&b.name, &quals]),
        join(&[&b.name, &rest.replace('/', "_")]),
    );
    let names = [
        full.clone(),
        short.clone(),
        join(&[&full, &rev]),
        join(&[&short, &rev]),
    ];
    // The board's targets by their `.dts` files, each also in the short form.
    let mut targets = Vec::new();
    for dir in &b.path {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "dts") {
                let t = stem(&p).to_string();
                targets.push(t.replacen(&join(&[&b.name, soc]), &b.name, 1));
                targets.push(t);
            }
        }
    }
    let shown_read: Vec<String> = (read.iter())
        .map(|f| crate::slashed(shown(f, build)))
        .collect();
    let config = &build.config_dir;
    // A board overlay of the lookup: in `boards/`, or by its board name in the configuration
    // directory.
    let board_file = |f: &Path| {
        let d = f.parent();
        d == Some(&config.join("boards"))
            || (d == Some(config) && names.iter().any(|n| n == stem(f)))
    };
    // What this board reads: the board overlay the build found, else the name to create.
    let pick = (read.iter()).find(|f| board_file(f)).map_or_else(
        || {
            let name = if build.board.contains('/') {
                &full
            } else {
                &short
            };
            format!("boards/{name}.overlay")
        },
        |f| crate::slashed(shown(f, build)),
    );
    // The lookup found a board or SoC overlay in `boards/` or `socs/`, so it read nothing from the
    // configuration directory; or it found a board overlay there, so it skipped `app.overlay`.
    let user = || (info.cmake.devicetree.user_files.iter()).map(|f| build.app_dir.join(f));
    let sub = user().any(|f| {
        f.parent() == Some(&config.join("boards")) || f.parent() == Some(&config.join("socs"))
    });
    let found = sub || user().any(|f| board_file(&f));
    // A DTC_OVERLAY_FILE given with the build, here one with a name the lookup never finds,
    // replaces the lookup, so the build skipped nothing.
    let given = (info.cmake.devicetree.user_files.iter()).any(|f| {
        let f = build.app_dir.join(f);
        let s = stem(&f);
        let looked = |n: &str| s == n || s.starts_with(&format!("{n}_"));
        match f.parent() {
            Some(d) if d == config.join("boards") || d == config.join("socs") => false,
            Some(d) if d == config => !(looked("app") || names.iter().any(|n| looked(n))),
            _ => true,
        }
    });
    if given {
        return Vec::new();
    }
    let revision = |x: &str| {
        x.chars().all(|c| c.is_ascii_digit() || c == '_')
            || (x.len() == 1 && x.chars().all(|c| c.is_ascii_uppercase()))
    };
    let mut out = Vec::new();
    for (dir, kind) in [
        (config.join("boards"), 0),
        (config.join("socs"), 1),
        (config.clone(), 2),
    ] {
        let mut files: Vec<PathBuf> = (fs::read_dir(&dir).into_iter().flatten().flatten())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "overlay"))
            .filter(|p| !canon.contains(&canonical(p)))
            .collect();
        files.sort();
        for f in files {
            let s = stem(&f);
            let suffix = |names: &[&str]| {
                let x = names
                    .iter()
                    .find_map(|n| s.strip_prefix(n)?.strip_prefix('_'))?;
                (!revision(x)).then(|| Skipped::Suffix(x.to_string()))
            };
            let named = |t: &String| {
                s == t
                    || s.strip_prefix(t.as_str())
                        .is_some_and(|r| r.starts_with('_'))
            };
            let ours = names.iter().any(|n| n == s);
            // FILE_SUFFIX: the build read `<s>_<suffix>.overlay` in place of this file.
            let swapped = (canon.iter()).any(|r| {
                r.parent() == Some(&canonical(&dir))
                    && !names.iter().any(|n| {
                        n.len() > s.len() && (stem(r) == n || stem(r).starts_with(&format!("{n}_")))
                    })
                    && (stem(r).strip_prefix(s))
                        .and_then(|x| x.strip_prefix('_'))
                        .is_some_and(|x| !revision(x))
            });
            let plain = match kind {
                0 => ours,
                1 => s == quals,
                _ => s == "app",
            };
            if plain && swapped {
                continue;
            }
            let skipped = match kind {
                0 if ours => Some(Skipped::Stale),
                0 if targets.iter().any(|t| t == s) => None,
                0 if names.iter().any(|n| s.starts_with(&format!("{n}_"))) => {
                    suffix(&names.iter().map(String::as_str).collect::<Vec<_>>())
                }
                0 if named(&b.name) && !targets.iter().any(named) => Some(Skipped::NoTarget),
                1 if s == quals => Some(Skipped::Stale),
                1 => suffix(&[&quals]),
                2 if (s == "app" && found) || (ours && sub) => Some(Skipped::App),
                2 if s == "app" || ours => Some(Skipped::Stale),
                _ => None,
            };
            let Some(skipped) = skipped else { continue };
            let base = s.rsplit_once('_').map_or(s, |(b, _)| b);
            let (why, fix) = match skipped {
                Skipped::Stale => (
                    "Zephyr looks for overlays on the first CMake run only and keeps what it \
                     found in DTC_OVERLAY_FILE in CMakeCache.txt; this file is not in that list."
                        .to_string(),
                    "run a pristine build (west build -p) so Zephyr finds it".to_string(),
                ),
                Skipped::Suffix(x) => (
                    format!(
                        "Zephyr reads {s}.overlay in place of {base}.overlay only when the \
                         build sets FILE_SUFFIX={x}."
                    ),
                    format!("build with -DFILE_SUFFIX={x} to use it; this board reads {pick}"),
                ),
                Skipped::NoTarget => (
                    format!(
                        "Zephyr reads boards/<board>_<qualifiers>.overlay, for this target \
                         {full}.overlay or {short}.overlay; {s} names no target of {}.",
                        b.name
                    ),
                    format!("rename it to {pick}"),
                ),
                Skipped::App => (
                    format!(
                        "Zephyr reads {s}.overlay only when it finds no board or SoC overlay, \
                         and this build found {pick}."
                    ),
                    format!("move its contents into {pick}, or pass it in EXTRA_DTC_OVERLAY_FILE"),
                ),
            };
            let reads = match shown_read.is_empty() {
                true => "no overlay".to_string(),
                false => shown_read.join(", "),
            };
            out.push(Problem {
                severity: Severity::Warning,
                kind: Check::Override,
                node: String::new(),
                property: None,
                message: format!(
                    "{} is not read: this build reads {reads}",
                    crate::slashed(shown(&f, build))
                ),
                why,
                fix,
                at: Some(Origin {
                    file: f.strip_prefix(root).unwrap_or(&f).to_path_buf(),
                    line: 1,
                }),
                row: 0,
                edit: None,
                chain: Vec::new(),
            });
        }
    }
    out
}

/// Why a dependency of a device is not ready at boot.
enum Broken<'a> {
    Status(&'a str),
    /// No driver is built for it; what Kconfig says.
    NoDriver(Option<Why>),
    Deferred,
}

/// Okay nodes that become devices but whose driver takes a dependency (Zephyr's `REQUIRES_ORDS`)
/// as a device that is not ready at boot, one problem per node with the chain to the first broken
/// link: a node that is not okay, one without a built driver, or one with `zephyr,deferred-init`.
/// A dependency counts only when the object that defines the node's device references the
/// dependency's device, so nodes that are never devices (pinctrl states, the root, simple-bus,
/// nodes without a driver) and dependencies the driver reads only as data drop out. A build that
/// stopped before it compiled every source may lack a driver's object, so there a missing driver
/// breaks no chain. `overlay` is the file a fix that enables a node goes to.
pub fn not_ready(
    merged: &Doc,
    usage: &usage::Index,
    kconfig: &kconfig::Index,
    overlay: &Path,
) -> Vec<Problem> {
    let mut out = Vec::new();
    for d in merged.walk().filter(|n| n.okay()) {
        if usage.device(&d.path).is_none() {
            continue;
        }
        let Some((chain, why)) = broken(merged, usage, kconfig, &d.path) else {
            continue;
        };
        let r = *chain.last().expect("a chain has a broken link");
        let names: Vec<&str> = chain.iter().map(|n| who(n)).collect();
        let users = match chain.len() {
            1 => format!("{}'s driver takes {} as a device", who(d), who(r)),
            _ => format!(
                "{}'s driver takes {} as a device, and each of them the next",
                who(d),
                names[0]
            ),
        };
        let status = r.prop("status");
        let (what, why, fix, at, edit) = match why {
            Broken::Status(s) => (
                format!("is {s}"),
                format!("{users}, and Zephyr makes devices only for okay nodes."),
                format!(
                    "set status = \"okay\" on {} in {}",
                    who(r),
                    crate::slashed(overlay)
                ),
                status.and_then(|p| p.origin.clone()).or(r.origin.clone()),
                Some(Edit::Enable(r.path.clone())),
            ),
            Broken::NoDriver(w) => (
                "has no driver".to_string(),
                format!(
                    "{users}, but this build has no driver for {}{}.",
                    who(r),
                    w.as_ref().map(|w| format!(": {w}")).unwrap_or_default()
                ),
                match w {
                    Some(Why::DriverOff { name, .. }) => {
                        format!("set CONFIG_{name}=y in the application's prj.conf")
                    }
                    _ => format!("enable a driver for {} in Kconfig", who(r)),
                },
                r.origin.clone(),
                None,
            ),
            Broken::Deferred => (
                "starts only on device_init()".to_string(),
                format!(
                    "{users}, and {} has zephyr,deferred-init, so Zephyr starts it only when \
                     code calls device_init() on it.",
                    who(r)
                ),
                format!(
                    "call device_init() on {} before {} starts, or remove zephyr,deferred-init \
                     in {}",
                    who(r),
                    who(d),
                    place(
                        r.prop("zephyr,deferred-init")
                            .and_then(|p| p.origin.as_ref())
                    )
                ),
                r.prop("zephyr,deferred-init")
                    .and_then(|p| p.origin.clone()),
                None,
            ),
        };
        out.push(Problem {
            severity: Severity::Error,
            kind: Check::Boot,
            node: d.path.clone(),
            property: None,
            message: match names.split_first() {
                Some((first, [_, ..])) => format!(
                    "{} not ready at boot: {first} needs {}, which {what}",
                    who(d),
                    names[1..].join(", which needs ")
                ),
                _ => format!("{} not ready at boot: {} {what}", who(d), who(r)),
            },
            why,
            fix,
            at,
            row: d.row,
            edit,
            chain: (std::iter::once(who(d)).chain(names))
                .map(str::to_string)
                .chain([what])
                .collect(),
        });
    }
    out
}

/// The dependencies from `path` down to the first one that is not ready at boot, and why.
fn broken<'a>(
    merged: &'a Doc,
    usage: &usage::Index,
    kconfig: &kconfig::Index,
    path: &str,
) -> Option<(Vec<&'a Node>, Broken<'a>)> {
    for r in usage.requires(path).filter(|r| usage.takes(path, r)) {
        let Some(n) = merged.find_path(r) else {
            continue;
        };
        let why = if !n.okay() {
            Broken::Status(n.status())
        } else if usage.device(r).is_none() && !usage.partial {
            Broken::NoDriver(kconfig.report(merged, n).why.into_iter().next())
        } else if usage.device(r).is_none() {
            continue;
        } else if n.prop("zephyr,deferred-init").is_some() {
            Broken::Deferred
        } else if let Some((mut chain, why)) = broken(merged, usage, kconfig, r) {
            chain.insert(0, n);
            return Some((chain, why));
        } else {
            continue;
        };
        return Some((vec![n], why));
    }
    None
}

/// Whether the build reads the node `n`, which is not okay, as data: a compiled source names it, or
/// an okay node depends on it, as a driver that reads a disabled clock's frequency.
fn read(usage: &usage::Index, merged: &Doc, n: &Node) -> bool {
    let uses = usage.uses(merged, Path::new(""), n);
    uses.iter().any(|u| match &u.how {
        usage::How::Text(_) => true,
        usage::How::RequiredBy(p) => merged
            .find_path(p)
            .is_some_and(|d| off(merged, d).is_none()),
        _ => false,
    })
}

/// The node an overlay block writes into: `&label/child`, `&{/path}/child` or a full path.
fn target<'a>(merged: &'a Doc, path: &str) -> Option<&'a Node> {
    let Some(r) = path.strip_prefix('&') else {
        return merged.find_path(path);
    };
    let (base, tail) = match r.strip_prefix('{') {
        Some(b) => {
            let (p, t) = b.split_once('}')?;
            (merged.find_path(p)?, t)
        }
        None => {
            let (l, t) = r.split_at(r.find('/').unwrap_or(r.len()));
            (merged.find_label(l)?, t)
        }
    };
    match (base.path.as_str(), tail) {
        (_, "") => Some(base),
        ("/", t) => merged.find_path(t),
        (b, t) => merged.find_path(&format!("{b}{t}")),
    }
}

/// The node or its nearest ancestor that is not okay, unless "reserved" (another core owns it).
pub(crate) fn off<'a>(merged: &'a Doc, node: &'a Node) -> Option<&'a Node> {
    let mut path = node.path.as_str();
    loop {
        let n = merged.find_path(path)?;
        if !n.okay() {
            return (n.status() != "reserved").then_some(n);
        }
        path = match path.rsplit_once('/')? {
            ("", "") => return None,
            ("", _) => "/",
            (p, _) => p,
        };
    }
}

fn canonical(p: &Path) -> PathBuf {
    dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn stem(p: &Path) -> &str {
    p.file_stem().and_then(|s| s.to_str()).unwrap_or_default()
}

/// `f` relative to the application's configuration directory when inside it.
fn shown<'a>(f: &'a Path, build: &Build) -> &'a Path {
    f.strip_prefix(&build.config_dir).unwrap_or(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source;

    /// An application for `demo/soc1/cpu0` (board targets cpu0 and cpu1) in a fresh scratch
    /// directory, built with its board overlay and `extra.overlay`, which sets u1's speed again;
    /// u2 is disabled. Returns the workspace and the build.
    fn demo(tag: &str) -> (PathBuf, Build) {
        let ws = std::env::temp_dir().join(format!(
            "{}-effect-{tag}-{}",
            crate::NAME,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&ws);
        let write = |rel: &str, text: &str| {
            let p = ws.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        let block =
            |label: &str, speed: u32| format!("&{label} {{\n\tcurrent-speed = <{speed}>;\n}};\n");
        write(
            "app/boards/demo_soc1_cpu0.overlay",
            &(block("u1", 9600) + "\n" + &block("u2", 9600)),
        );
        write("app/extra.overlay", &block("u1", 115200));
        for f in [
            "app/app.overlay",
            "app/bt.overlay",
            "app/boards/demo.overlay",
            "app/boards/demo_soc1_cpu0_fast.overlay",
            "app/boards/demo_soc1_cpu1.overlay",
            "app/boards/demo_soc1_cpu0_2_0_0.overlay",
            "app/boards/other.overlay",
            "app/socs/soc1_cpu0.overlay",
            "board/demo_soc1_cpu0.dts",
            "board/demo_soc1_cpu1.dts",
        ] {
            write(f, "/ { };\n");
        }
        write(
            "build/build_info.yml",
            &format!(
                "cmake:\n  board:\n    name: 'demo'\n    path:\n     - '{}'\n    qualifiers: \
                 'soc1/cpu0'\n    revision: ''\n  devicetree:\n    user-files:\n     - '{}'\n    \
                 extra-user-files:\n     - 'extra.overlay'\n",
                ws.join("board").display(),
                ws.join("app/boards/demo_soc1_cpu0.overlay").display()
            ),
        );
        let app = ws.join("app");
        let build = Build {
            dir: ws.join("build"),
            dts: ws.join("build/zephyr/zephyr.dts"),
            zephyr_base: ws.join("zephyr"),
            app_dir: app.clone(),
            config_dir: app,
            board: "demo/soc1/cpu0".into(),
            overlays: Vec::new(),
            conf_file: None,
            binding_dirs: Vec::new(),
            west_root: Some(ws.clone()),
        };
        (ws, build)
    }

    /// The merged tree of [`demo`].
    const MERGED: &str = r#"/dts-v1/;
/ {
	u1: serial@1 {
		current-speed = < 0x1c200 >; /* in build/zephyr/extra.overlay:2 */
	};
	u2: serial@2 {
		current-speed = < 0x2580 >;  /* in app/boards/demo_soc1_cpu0.overlay:6 */
		status = "disabled";
	};
};
"#;

    #[test]
    fn overrides_and_unread_overlays() {
        let (ws, build) = demo("unread");
        let merged = source::parse(MERGED);
        // The preprocessed tree: the board, then the overlays; the relative extra overlay as the
        // preprocessor names it.
        let read = |f: &str| fs::read_to_string(ws.join(f)).unwrap();
        let pre = format!(
            "# 1 {:?}\n/ {{\n\tu1: serial@1 {{ current-speed = <1>; }};\n\t\
             u2: serial@2 {{ status = \"disabled\"; }};\n}};\n# 1 {:?}\n{}# 1 \"./extra.overlay\"\n{}",
            ws.join("board/demo_soc1_cpu0.dts"),
            ws.join("app/boards/demo_soc1_cpu0.overlay"),
            read("app/boards/demo_soc1_cpu0.overlay"),
            read("app/extra.overlay"),
        );
        let built = Built::new(&pre, Path::new("zephyr.dts"));
        let mut problems = overrides(&build, &built, &ws, &merged, None);
        problems.extend(unread(&build, &ws));
        let found: Vec<(Severity, &str, String, usize)> = (problems.iter())
            .map(|p| {
                (
                    p.severity,
                    p.node.as_str(),
                    p.message.clone(),
                    p.at.as_ref().unwrap().line,
                )
            })
            .collect();
        let reads = "this build reads boards/demo_soc1_cpu0.overlay, extra.overlay";
        assert_eq!(
            found,
            [
                (
                    Severity::Note,
                    "/serial@1",
                    "current-speed = <9600> is replaced by <115200> in extra.overlay:2".into(),
                    2
                ),
                (
                    Severity::Note,
                    "/serial@2",
                    "u2 is disabled, so this block has no effect".into(),
                    5
                ),
                (
                    Severity::Warning,
                    "",
                    format!("boards/demo.overlay is not read: {reads}"),
                    1
                ),
                (
                    Severity::Warning,
                    "",
                    format!("boards/demo_soc1_cpu0_fast.overlay is not read: {reads}"),
                    1
                ),
                (
                    Severity::Warning,
                    "",
                    format!("socs/soc1_cpu0.overlay is not read: {reads}"),
                    1
                ),
                (
                    Severity::Warning,
                    "",
                    format!("app.overlay is not read: {reads}"),
                    1
                ),
            ],
            "{problems:#?}"
        );
        let fix = |i: usize| problems[i].fix.as_str();
        assert_eq!(fix(2), "rename it to boards/demo_soc1_cpu0.overlay");
        assert!(
            problems[2]
                .why
                .contains("demo_soc1_cpu0.overlay or demo_cpu0.overlay")
        );
        assert!(fix(3).starts_with("build with -DFILE_SUFFIX=fast"));
        assert!(fix(4).contains("west build -p"));
        assert!(
            problems[5]
                .why
                .contains("found boards/demo_soc1_cpu0.overlay")
        );
        assert_eq!(
            problems[0].at.as_ref().unwrap().file,
            Path::new("app/boards/demo_soc1_cpu0.overlay")
        );
        let info = ws.join("build/build_info.yml");
        let board = ws.join("app/boards/demo_soc1_cpu0.overlay");
        let given = fs::read_to_string(&info).unwrap();
        let with = |file: &str| {
            fs::write(&info, given.replace(&*board.to_string_lossy(), file)).unwrap();
            let problems = unread(&build, &ws);
            (problems.iter())
                .map(|p| {
                    (
                        p.message.split(' ').next().unwrap().to_string(),
                        p.fix.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        // FILE_SUFFIX=fast reads the suffixed board overlay in place of the plain one.
        let fast = with(
            &ws.join("app/boards/demo_soc1_cpu0_fast.overlay")
                .to_string_lossy(),
        );
        assert!(
            !fast
                .iter()
                .any(|(f, _)| f == "boards/demo_soc1_cpu0.overlay"),
            "{fast:#?}"
        );
        // A board overlay in the configuration directory replaces app.overlay.
        fs::write(ws.join("app/demo_soc1_cpu0.overlay"), "/ { };\n").unwrap();
        let legacy = with(&ws.join("app/demo_soc1_cpu0.overlay").to_string_lossy());
        let app = legacy.iter().find(|(f, _)| f == "app.overlay").unwrap();
        assert!(
            app.1
                .starts_with("move its contents into demo_soc1_cpu0.overlay")
        );
        // Zephyr reads every board-named overlay in the configuration directory, so one made after
        // the build is stale.
        fs::write(ws.join("app/demo_cpu0.overlay"), "/ { };\n").unwrap();
        let legacy = with(&ws.join("app/demo_soc1_cpu0.overlay").to_string_lossy());
        let short = legacy
            .iter()
            .find(|(f, _)| f == "demo_cpu0.overlay")
            .unwrap();
        assert!(short.1.contains("west build -p"), "{legacy:#?}");
        fs::remove_file(ws.join("app/demo_cpu0.overlay")).unwrap();
        // A DTC_OVERLAY_FILE given with the build replaces the lookup, so nothing is skipped.
        fs::write(
            &info,
            given.replace(&*board.to_string_lossy(), "bt.overlay"),
        )
        .unwrap();
        assert_eq!(unread(&build, &ws).len(), 0);
        fs::remove_dir_all(&ws).unwrap();
    }

    /// A block in a disabled node the build reads as data, here because the okay u1 depends on
    /// u2, is no note once the build is scanned.
    #[test]
    fn disabled_node_read_by_the_build() {
        let (ws, build) = demo("read");
        let merged = source::parse(MERGED);
        let pre = format!(
            "# 1 {:?}\n/ {{\n\tu1: serial@1 {{ }};\n\tu2: serial@2 {{ status = \"disabled\"; }};\n}};\n\
             # 1 {:?}\n&u2 {{\n\tcurrent-speed = <9600>;\n}};\n",
            ws.join("board/demo_soc1_cpu0.dts"),
            ws.join("app/boards/demo_soc1_cpu0.overlay"),
        );
        let built = Built::new(&pre, Path::new("zephyr.dts"));
        let notes = |u: Option<&usage::Index>| overrides(&build, &built, &ws, &merged, u).len();
        assert_eq!(notes(None), 1);
        let generated = build.dir.join("zephyr/include/generated/zephyr");
        fs::create_dir_all(&generated).unwrap();
        fs::write(build.dir.join("compile_commands.json"), "[]").unwrap();
        let header = |supports: &str| {
            let text = format!(
                "/*\n * Node dependency ordering (ordinal and path):\n *   1 /serial@1\n *   2 \
                 /serial@2\n */\n#define DT_N_S_serial_2_SUPPORTS_ORDS \\\n{supports}\n"
            );
            fs::write(generated.join("devicetree_generated.h"), text).unwrap();
            usage::Index::new(&build.dir, &build.zephyr_base, None).unwrap()
        };
        assert_eq!(notes(Some(&header("\t1, /* /serial@1 */"))), 0);
        assert_eq!(notes(Some(&header(""))), 1);
        fs::remove_dir_all(&ws).unwrap();
    }

    /// With one qualifier the short name is the board name, and the full name read by the build
    /// is not a FILE_SUFFIX form of it, so the plain board overlay is still reported.
    #[test]
    fn single_qualifier_reports_plain_board_overlay() {
        let (ws, mut build) = demo("single");
        build.board = "demo/soc1".into();
        fs::write(ws.join("app/boards/demo_soc1.overlay"), "/ { };\n").unwrap();
        let info = ws.join("build/build_info.yml");
        let text = fs::read_to_string(&info)
            .unwrap()
            .replace("'soc1/cpu0'", "'soc1'")
            .replace("demo_soc1_cpu0.overlay", "demo_soc1.overlay");
        fs::write(&info, text).unwrap();
        let problems = unread(&build, &ws);
        assert!(
            (problems.iter()).any(|p| p.message.starts_with("boards/demo.overlay is not read")),
            "{problems:#?}"
        );
        fs::remove_dir_all(&ws).unwrap();
    }

    /// A FILE_SUFFIX overlay of the full name swaps only that name, so the plain board overlay
    /// is still reported.
    #[test]
    fn suffixed_full_name_reports_plain_board_overlay() {
        let (ws, mut build) = demo("suffixed");
        build.board = "demo/soc1".into();
        fs::write(ws.join("app/boards/demo_soc1_fast.overlay"), "/ { };\n").unwrap();
        let info = ws.join("build/build_info.yml");
        let text = fs::read_to_string(&info)
            .unwrap()
            .replace("'soc1/cpu0'", "'soc1'")
            .replace("demo_soc1_cpu0.overlay", "demo_soc1_fast.overlay");
        fs::write(&info, text).unwrap();
        let problems = unread(&build, &ws);
        assert!(
            (problems.iter()).any(|p| p.message.starts_with("boards/demo.overlay is not read")),
            "{problems:#?}"
        );
        fs::remove_dir_all(&ws).unwrap();
    }

    /// The real builds have no write without effect and no unread overlay, and every device can
    /// be ready: nRF54H20 uart136 requires the disabled fll16m, but its driver reads only
    /// fll16m's clock-frequency and never takes it as a device.
    #[test]
    fn real_builds() {
        for name in [
            "nrf54h20dk-all",
            "stm32n6570_dk-all",
            "stm32h5f5j_dk-all",
            "mimxrt1170_evk-all",
        ] {
            let Some((ws, dir)) = crate::big_build(name) else {
                continue;
            };
            let b = crate::build::discover(&dir).unwrap();
            let merged = source::parse(&fs::read_to_string(&b.dts).unwrap());
            let pre = fs::read_to_string(dir.join("zephyr/zephyr.dts.pre")).unwrap();
            let built = Built::new(&pre, &b.dts);
            let app = Some(b.app_dir.as_path());
            let usage = usage::Index::new(&dir, &b.zephyr_base, app).unwrap();
            let kconfig = kconfig::Index::new(&dir, &b.zephyr_base, app).unwrap();
            let mut found = overrides(&b, &built, &ws, &merged, Some(&usage));
            found.extend(unread(&b, &ws));
            found.extend(not_ready(&merged, &usage, &kconfig, Path::new("a.overlay")));
            assert!(found.is_empty(), "{name}: {found:#?}");
            if name == "nrf54h20dk-all" {
                let uart136 = merged.find_label("uart136").unwrap();
                assert!(usage.requires(&uart136.path).any(|r| r == "/clocks/fll16m"));
                assert!(!usage.takes(&uart136.path, "/clocks/fll16m"));
            }
        }
    }

    /// A kernel board's `.dts` block that writes into a node the SoC include leaves disabled, and
    /// a child it adds under one; not the SoC include's own writes, a node the `.dts` disables
    /// itself, nor a simple framebuffer.
    #[test]
    fn kernel_board_writes() {
        let pre = "# 1 \"/k/soc.dtsi\"\n/ {\n\tu1: uart1 { status = \"disabled\"; };\n\
                   \tu2: uart2 { };\n\tbus: bus { status = \"disabled\"; };\n\
                   \tfb: fb { compatible = \"simple-framebuffer\"; status = \"disabled\"; };\n};\n\
                   &u1 { clock-frequency = <1>; };\n\
                   # 1 \"/k/board.dts\"\n&u1 { current-speed = <2>; };\n\
                   &u2 { current-speed = <2>; };\n&u2 { status = \"disabled\"; };\n\
                   &bus { dev { reg = <1>; }; };\n&fb { width = <1>; };\n";
        let merged = source::parse(
            "/ {\n\tu1: uart1 {\n\t\tstatus = \"disabled\"; /* in /k/soc.dtsi:3 */\n\
             \t\tclock-frequency = <1>; /* in /k/soc.dtsi:8 */\n\
             \t\tcurrent-speed = <2>; /* in /k/board.dts:1 */\n\t};\n\
             \tu2: uart2 {\n\t\tcurrent-speed = <2>; /* in /k/board.dts:2 */\n\
             \t\tstatus = \"disabled\"; /* in /k/board.dts:3 */\n\t};\n\
             \tbus: bus {\n\t\tstatus = \"disabled\"; /* in /k/soc.dtsi:5 */\n\
             \t\tdev { reg = <1>; /* in /k/board.dts:4 */ };\n\t};\n\
             \tfb: fb {\n\t\tcompatible = \"simple-framebuffer\"; /* in /k/soc.dtsi:6 */\n\
             \t\tstatus = \"disabled\"; /* in /k/soc.dtsi:6 */\n\
             \t\twidth = <1>; /* in /k/board.dts:5 */\n\t};\n};\n",
        );
        let built = Built::new(pre, Path::new("/k/board.dtb"));
        let found: Vec<(String, String)> = (kernel_writes(&built, &merged).into_iter())
            .map(|p| (p.message, place(p.at.as_ref())))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "u1 is disabled, so this block has no effect".to_string(),
                    "/k/board.dts:1".to_string()
                ),
                (
                    "dev is inside disabled bus, so it has no effect".into(),
                    "/k/board.dts:4".into()
                ),
            ]
        );
    }
}
