//! A Zephyr build, or a devicetree file opened alone, as dtective reads it: the merged tree, the
//! files that build it, the bindings, the build's scans and what the checks found. The TUI and
//! the command line both start here.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result};

use crate::binding::{self, Binding};
use crate::build::{self, Build};
use crate::check::{self, Check, Edit, Problem, Severity};
use crate::config;
use crate::conflict::{self, Claim};
use crate::effect;
use crate::explain::{self, Explained};
use crate::kconfig;
use crate::kind;
use crate::source::{self, Built, Doc, Node, Property, squash};
use crate::usage::{self, How, Index, Use};

pub struct Project {
    pub build: Option<Build>,
    /// The directory or file opened, which a reload discovers the build from again.
    opened: PathBuf,
    /// The files whose change on disk reloads.
    pub watch: Watch,
    /// West workspace: origin comment paths are relative to it.
    pub root: Option<PathBuf>,
    pub binding_dirs: Vec<PathBuf>,
    /// The merged `zephyr.dts`, or the file opened alone.
    pub dts: PathBuf,
    pub merged_text: String,
    /// The tree's document.
    pub merged: Doc,
    /// The tree as the build put it together, every file's blocks in build order.
    pub built: Built,
    /// Binding files by compatible.
    pub binding_index: binding::Index,
    /// The Zephyr tree the config names, over the build's own.
    base: Option<PathBuf>,
    /// Every binding of each compatible in the merged tree, read when first asked for.
    bindings: OnceCell<HashMap<String, Vec<Binding>>>,
    /// The build's sources and objects, and its Kconfig files: `None` until scanned.
    pub index: Option<Result<Index, String>>,
    pub kconfig: Option<Result<kconfig::Index, String>>,
    /// How many sources are newer than the build.
    pub stale: usize,
    /// The build log to explain.
    pub log: Option<PathBuf>,
    /// The checks of the merged tree; dtc's messages and the build log's errors, `None` until
    /// [`Slow::run`] gives them, or for a build, until both build scans are done.
    pub checks: Vec<Problem>,
    pub dtc: Option<Result<Vec<Problem>, String>>,
    pub explained: Option<Result<Vec<Explained>, String>>,
    kinds: OnceCell<HashMap<String, kind::Kind>>,
    /// Nordic pin function names, read once from the build's Zephyr tree.
    functions: OnceCell<HashMap<u64, String>>,
    /// What CMake's `dt_*` functions read, see [`Project::cmake`].
    cmake: OnceCell<BTreeMap<String, String>>,
    /// Source files read for their blocks and values as written; `None` when one does not read.
    written: RefCell<HashMap<PathBuf, Option<(String, Doc)>>>,
}

/// What dtc and the build log need, owned, so that they can run on another thread.
pub struct Slow {
    text: String,
    log: Option<PathBuf>,
    dir: PathBuf,
    dts: PathBuf,
    root: PathBuf,
}

/// What [`Slow::run`] and the two halves of [`Scan`] give, one at a time, for [`Project::take`].
#[expect(clippy::large_enum_variant, reason = "one of each per scan or check")]
pub enum Done {
    Dtc(Result<Vec<Problem>, String>),
    Log(Result<Vec<Explained>, String>),
    Index(Result<Index, String>),
    Kconfig(Result<kconfig::Index, String>),
}

/// What the build scans need, owned, so that they can run on other threads.
#[derive(Clone)]
pub struct Scan {
    dir: PathBuf,
    base: PathBuf,
    app: PathBuf,
}

/// Why a node has no Kconfig link to show, and whether that is an error.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Note {
    pub text: String,
    pub error: bool,
}

impl Note {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Note { text, error: false }
    }
}

impl Project {
    /// A build or application directory opens the merged tree; a file opens alone. `log` is a build
    /// log to explain, else the build directory's `build.log` when there is one. The build is not
    /// scanned and not checked yet.
    pub fn open(arg: &Path, log: Option<PathBuf>, cfg: &config::Zephyr) -> Result<Self> {
        let arg = dunce::canonicalize(arg).with_context(|| crate::slashed(arg))?;
        let build = if arg.is_file() {
            None
        } else {
            Some(build::discover(&arg)?)
        };
        let dts = build.as_ref().map_or(arg.clone(), |b| b.dts.clone());
        let text = fs::read_to_string(&dts).with_context(|| crate::slashed(&dts))?;
        let root = (cfg.workspace.clone())
            .or_else(|| build.as_ref()?.west_root.clone())
            .or_else(|| Some(dts.ancestors().find(|d| d.join(".west").is_dir())?.into()));
        let binding_dirs = match &build {
            Some(b) => b.binding_dirs.clone(),
            None => (cfg.base.clone())
                .or_else(|| Some(root.as_ref()?.join("zephyr")))
                .map(|b| vec![b.join("dts/bindings")])
                .unwrap_or_default(),
        };
        let saved = build.as_ref().map(|b| b.dir.join("build.log"));
        let mut p = Project {
            opened: arg,
            watch: Watch::default(),
            binding_index: binding::Index::new(&binding_dirs),
            stale: build.as_ref().map_or(0, |b| build::stale(b).len()),
            log: log.or(saved.filter(|l| l.is_file())),
            merged: source::parse(&text),
            merged_text: text,
            built: Built::default(),
            base: cfg.base.clone(),
            build,
            root,
            binding_dirs,
            dts,
            bindings: OnceCell::new(),
            index: None,
            kconfig: None,
            checks: Vec::new(),
            dtc: None,
            explained: None,
            kinds: OnceCell::new(),
            functions: OnceCell::new(),
            cmake: OnceCell::new(),
            written: RefCell::default(),
        };
        p.read_built();
        p.watch.add(p.inputs());
        Ok(p)
    }

    /// The build's `zephyr.dts.pre`, else the merged text as the one file.
    fn read_built(&mut self) {
        let pre = (self.build.as_ref()).map(|b| b.dir.join("zephyr/zephyr.dts.pre"));
        self.built = match pre.and_then(|p| fs::read_to_string(p).ok()) {
            Some(t) => Built::new(&t, &self.dts),
            None => Built::new(&self.merged_text, &self.dts),
        };
        self.written = RefCell::default();
    }

    /// Discover the build again and read the merged tree and the files that build it, and say
    /// which nodes the new tree changed; an error leaves the old tree.
    pub fn reload(&mut self) -> Result<HashSet<String>, String> {
        if let Some(old) = &self.build {
            let b = build::discover(&self.opened).map_err(|e| format!("{e:#}"))?;
            let saved = |b: &Build| b.dir.join("build.log");
            // A log the build wrote follows the build; one given at the start stays.
            let given = self.log.take().filter(|l| *l != saved(old));
            self.log = given.or(Some(saved(&b)).filter(|l| l.is_file()));
            (self.dts, self.binding_dirs) = (b.dts.clone(), b.binding_dirs.clone());
            self.stale = build::stale(&b).len();
            self.build = Some(b);
        }
        // Stamped before they are read, so a change made while reading is seen again.
        self.watch.add(self.inputs());
        let read = fs::read_to_string(&self.dts);
        let mut changed = HashSet::new();
        if let Ok(t) = &read {
            let old = std::mem::replace(&mut self.merged, source::parse(t));
            (changed, self.merged_text) = (self.merged.changed(&old), t.clone());
        }
        (self.kinds, self.cmake) = (OnceCell::new(), OnceCell::new());
        self.binding_index = binding::Index::new(&self.binding_dirs);
        self.bindings = OnceCell::new();
        self.read_built();
        read.map(|_| changed)
            .map_err(|e| format!("{}: {e}", crate::slashed(&self.dts)))
    }

    /// The files a new build rewrites, which a reload reads again: the merged tree, the build
    /// log, and what the build scans read.
    pub fn inputs(&self) -> Vec<PathBuf> {
        let mut out = vec![self.dts.clone()];
        out.extend(self.log.clone());
        if let Some(b) = &self.build {
            let gen_h = "zephyr/include/generated/zephyr/devicetree_generated.h";
            let files = [
                gen_h,
                "zephyr/zephyr.dts.pre",
                "zephyr/.config",
                "compile_commands.json",
            ];
            out.extend(files.map(|f| b.dir.join(f)));
        }
        out
    }

    /// The build directory, the Zephyr tree and the application, as the build scans take them.
    pub fn scan_args(&self) -> Option<Scan> {
        let b = self.build.as_ref()?;
        let base = self.base.clone().unwrap_or(b.zephyr_base.clone());
        let (dir, app) = (b.dir.clone(), b.app_dir.clone());
        Some(Scan { dir, base, app })
    }

    /// Scan the build's sources and Kconfig files here and now.
    pub fn scan(&mut self) {
        let Some(s) = self.scan_args() else {
            return;
        };
        // One recheck for both; the build log waits for `check_all`.
        (self.index, self.kconfig) = (Some(s.index()), Some(s.kconfig()));
        self.recheck_ready();
    }

    /// Check the merged tree; dtc and the build log are left to the returned [`Slow`].
    pub fn check(&mut self) -> Slow {
        let overlay = self.overlay();
        let mut found = check::check(&self.merged, &self.binding_index, &overlay);
        found.extend(conflict::problems(&self.merged, &|n| self.node_binding(n)));
        found.sort_by_key(|p| (p.row, p.severity));
        let mut broken = HashMap::new();
        for n in self.merged.walk() {
            for c in n.compatibles() {
                let files = broken
                    .entry(c)
                    .or_insert_with(|| self.binding_index.broken(c));
                for (file, err) in files.iter() {
                    let compatible = n.prop("compatible");
                    found.push(Problem {
                        severity: Severity::Error,
                        kind: Check::Binding,
                        node: n.path.clone(),
                        property: Some("compatible".into()),
                        message: format!("binding {} does not load: {err}", self.rel(file)),
                        why: "A binding that does not load counts as no binding, so the node \
                              has none for this compatible."
                            .into(),
                        fix: format!("correct {}", crate::slashed(file)),
                        at: compatible.and_then(|p| p.origin.clone()),
                        row: compatible.map_or(n.row, |p| p.row),
                        edit: None,
                        chain: Vec::new(),
                    });
                }
            }
        }
        if let (Some(b), Some(root)) = (&self.build, &self.root) {
            found.extend(effect::overrides(
                b,
                &self.built,
                root,
                &self.merged,
                self.index(),
            ));
            found.extend(effect::unread(b, root));
        }
        found.extend(self.not_ready(&overlay));
        self.soften(&mut found);
        // Without bindings every node would lack one.
        if !self.has_bindings() {
            found.retain(|p| p.kind != Check::Binding);
        }
        (self.checks, self.dtc, self.explained) = (found, None, None);
        let dir = match &self.build {
            Some(b) => b.dir.clone(),
            None => (self.log.as_ref())
                .and_then(|l| l.parent())
                .unwrap_or(Path::new("."))
                .into(),
        };
        Slow {
            text: self.merged_text.clone(),
            log: self.log.clone().filter(|_| self.build.is_none()),
            dir,
            dts: self.dts.clone(),
            root: self.root.clone().unwrap_or_default(),
        }
    }

    /// Check every check, dtc and the build log included, here and now.
    pub fn check_all(&mut self) {
        let slow = self.check();
        slow.run(|d| self.take(d));
        self.explain_log();
    }

    /// Explain the build log against the build once both build scans are done; without a build,
    /// [`Slow::run`] explains it.
    fn explain_log(&mut self) {
        let (Some(_), Some(log), Some(_), Some(_)) =
            (&self.build, &self.log, &self.index, &self.kconfig)
        else {
            return;
        };
        let found = fs::read(log)
            .map(|b| explain::in_project(&String::from_utf8_lossy(&b), self))
            .map_err(|e| format!("{}: {e}", crate::slashed(log)));
        self.explained = Some(found);
    }

    /// Keep what [`Slow::run`] or a [`Scan`] gave; a scan checks the devices again.
    pub fn take(&mut self, d: Done) {
        match d {
            Done::Dtc(r) => self.dtc = Some(r),
            Done::Log(r) => self.explained = Some(r),
            Done::Index(r) => {
                self.index = Some(r);
                self.recheck_ready();
                self.explain_log();
            }
            Done::Kconfig(r) => {
                self.kconfig = Some(r);
                self.recheck_ready();
                self.explain_log();
            }
        }
    }

    /// The overlay a fix goes to, relative to the workspace.
    fn overlay(&self) -> PathBuf {
        let o = (self.build.as_ref()).map_or(self.dts.clone(), build::edit_overlay);
        PathBuf::from(self.rel(&o))
    }

    /// Whether any binding directory is there.
    pub fn has_bindings(&self) -> bool {
        self.binding_dirs.iter().any(|d| d.is_dir())
    }

    /// The devices not ready at boot, once the build's usage and Kconfig scans are done.
    fn not_ready(&self, overlay: &Path) -> Vec<Problem> {
        match (&self.index, &self.kconfig) {
            (Some(Ok(i)), Some(Ok(k))) => effect::not_ready(&self.merged, i, k, overlay),
            _ => Vec::new(),
        }
    }

    /// Check the devices again when a build scan finishes.
    fn recheck_ready(&mut self) {
        let mut found = Vec::new();
        self.checks.retain(|p| p.kind != Check::Boot);
        // Which disabled nodes the build reads is known only now; the order is that of check.
        if let (Some(b), Some(root)) = (&self.build, &self.root) {
            self.checks.retain(|p| p.kind != Check::Override);
            found.extend(effect::overrides(
                b,
                &self.built,
                root,
                &self.merged,
                self.index(),
            ));
            found.extend(effect::unread(b, root));
        }
        found.extend(self.not_ready(&self.overlay()));
        self.checks.extend(found);
        let mut checks = std::mem::take(&mut self.checks);
        self.soften(&mut checks);
        self.checks = checks;
    }

    /// A device's reference to a disabled node as a note when the build shows its driver does
    /// not take that node's device, as when it only reads a clock's frequency at build time, and
    /// so for a chosen entry or alias whose node no compiled code takes as a device.
    fn soften(&self, found: &mut [Problem]) {
        let Some(Ok(index)) = &self.index else { return };
        for p in found.iter_mut().filter(|p| p.kind == Check::Reference) {
            let Some(Edit::Enable(dep)) = &p.edit else {
                continue;
            };
            let named = matches!(p.node.as_str(), "/chosen" | "/aliases");
            let why = if named && !index.referenced(dep) {
                "This build compiles no code that takes it as a device."
            } else if index.device(&p.node).is_some() && !index.takes(&p.node, dep) {
                "The build's driver for this node does not use it as a device, so the node still \
                 works."
            } else {
                continue;
            };
            if p.severity == Severity::Warning {
                p.severity = Severity::Note;
                p.why = format!("{} {why}", p.why);
            }
        }
    }

    /// The checks' problems and dtc's.
    pub fn all_problems(&self) -> impl Iterator<Item = &Problem> {
        self.checks
            .iter()
            .chain(self.dtc.iter().flatten().flatten())
    }

    pub fn index(&self) -> Option<&Index> {
        self.index.as_ref()?.as_ref().ok()
    }

    /// What CMake's `dt_*` functions read, by key as the build's `edt.pickle.cmake` writes it:
    /// `DT_PROP|/soc/serial@40004400|reg` is `1073759232;1024`. Empty without that file.
    pub fn cmake(&self) -> &BTreeMap<String, String> {
        self.cmake.get_or_init(|| {
            let file = (self.build.as_ref()).map(|b| b.dir.join("zephyr/edt.pickle.cmake"));
            (file.and_then(|f| fs::read_to_string(f).ok()))
                .map_or_else(BTreeMap::new, |t| cmake_file(&t))
        })
    }

    /// The Kconfig index for `n`, else why there is none.
    pub fn kconfig_for(&self, n: &Node) -> Result<&kconfig::Index, Note> {
        match &self.kconfig {
            _ if self.build.is_none() => Err(Note::new(
                "The Kconfig link needs a build: open a build directory.",
            )),
            None => Err(Note::new("Reading the Kconfig files.")),
            Some(Err(e)) => Err(Note {
                text: e.clone(),
                error: true,
            }),
            Some(Ok(_)) if n.compatibles().next().is_none() => Err(Note::new(
                "This node has no compatible, and Kconfig only knows nodes by their compatible.",
            )),
            Some(Ok(i)) => Ok(i),
        }
    }

    pub fn binding_of(&self, compatible: &str) -> Option<Binding> {
        binding::pick(self.all(compatible), compatible, &[]).cloned()
    }

    /// Every binding of `compatible`, if the merged tree has it.
    fn all(&self, compatible: &str) -> &[Binding] {
        let found = (self.bindings).get_or_init(|| self.binding_index.found(&self.merged));
        found.get(compatible).map_or(&[], Vec::as_slice)
    }

    /// The binding of `n` as [`binding::shown`] gives it, as the checks use it.
    pub fn node_binding(&self, n: &Node) -> Option<Binding> {
        binding::shown(n, &self.merged, &|c| self.all(c))
    }

    /// Every node's kind, by path.
    pub fn kinds(&self) -> &HashMap<String, kind::Kind> {
        self.kinds.get_or_init(|| {
            let folder = |c: &str| self.binding_index.folder(c);
            let app = self.build.as_ref().map(|b| b.app_dir.as_path());
            kind::kinds(&self.merged, &folder, &|c| self.binding_of(c), app)
        })
    }

    /// Every pin claim, the Nordic functions read once, other functions from the macros the
    /// pinctrl files write.
    pub fn claims(&self) -> Vec<Claim<'_>> {
        let functions = self.functions.get_or_init(|| match &self.build {
            Some(b) => crate::pin::nrf_functions(&b.zephyr_base),
            None => HashMap::new(),
        });
        let written = |p: &Property| {
            let o = p.origin.as_ref()?;
            self.as_written(&self.full(&o.file), o.line, &p.name)
        };
        conflict::claims(&self.merged, functions, &written)
    }

    /// The roles `/chosen` gives nodes, such as `console`, with the node's path.
    pub fn roles(&self) -> Vec<(String, String)> {
        let Some(chosen) = self.merged.find_path("/chosen") else {
            return Vec::new();
        };
        let role = |p: &Property| {
            let to = p.refs().first().copied().or(p.strs().next())?;
            let n = binding::target(&self.merged, to)?;
            let name = p.name.trim_start_matches("zephyr,");
            Some((name.to_string(), n.path.clone()))
        };
        chosen.props.iter().filter_map(role).collect()
    }

    /// What uses node `n`: drivers, code, the build tooling, Kconfig and other nodes, without the
    /// dependencies the tree already shows.
    pub fn uses_of(&self, n: &Node) -> Vec<Use> {
        let kconfig = self.kconfig.as_ref().and_then(|k| k.as_ref().ok());
        let mut uses = match &self.index {
            Some(Ok(i)) => {
                let mut u = i.uses(&self.merged, &self.dts, n);
                let config = |s: &str| kconfig.map(|k| k.value(s));
                u.extend(i.tools.uses(&self.merged, n, &config));
                u
            }
            _ => usage::node_uses(&self.merged, &self.dts, n),
        };
        if let Some(k) = kconfig {
            uses.extend(k.uses(&self.merged, n));
        }
        // The tree shows the node's ancestors and descendants, and a node that references this
        // one is listed with the property that does.
        let under = |a: &str, b: &str| b == "/" || a.starts_with(&format!("{b}/"));
        let family = |p: &str| under(&n.path, p) || under(p, &n.path);
        let refs: Vec<String> = (uses.iter())
            .filter_map(|u| match &u.how {
                How::Node { node, .. } => Some(node.clone()),
                _ => None,
            })
            .collect();
        uses.retain(|u| match &u.how {
            How::Requires(p) => !family(p),
            How::RequiredBy(p) => !family(p) && !refs.contains(p),
            _ => true,
        });
        uses
    }

    /// The node named by a label (with or without `&`) or a path.
    pub fn find(&self, name: &str) -> Option<&Node> {
        let name = name.trim_start_matches('&');
        match name.starts_with('/') {
            true => self.merged.find_path(name),
            false => self.merged.find_label(name),
        }
    }

    /// `f`, a path from an origin comment, in the west workspace when there is one.
    pub fn full(&self, f: &Path) -> PathBuf {
        self.root.as_ref().map_or(f.to_path_buf(), |r| r.join(f))
    }

    /// `p` relative to the west workspace when it is in it.
    pub fn rel(&self, p: &Path) -> String {
        let r = self.root.as_ref().and_then(|r| p.strip_prefix(r).ok());
        crate::slashed(r.unwrap_or(p))
    }

    /// The text of `file` and its parse, read once, given to `f`.
    pub fn with_file<T>(&self, file: &Path, f: impl FnOnce(Option<&(String, Doc)>) -> T) -> T {
        let mut docs = self.written.borrow_mut();
        let read = || {
            let text = fs::read_to_string(file).ok()?;
            let doc = source::parse(&text);
            Some((text, doc))
        };
        f(docs.entry(file.into()).or_insert_with(read).as_ref())
    }

    /// Property `name` at 1-based `line` of `file`, as written there.
    pub fn as_written(&self, file: &Path, line: usize, name: &str) -> Option<String> {
        let row = line.checked_sub(1)?;
        self.with_file(file, |d| {
            let mut props = d?.1.walk().flat_map(|n| &n.props);
            props
                .find(|p| p.name == name && p.row == row)
                .map(|p| squash(&p.raw))
        })
    }

    /// The node of the merged tree, and the property, that 1-based `line` of `file` writes, as
    /// the build read it; `None` for a line outside every block, or in a node the tree lacks.
    pub fn at(&self, file: &Path, line: usize) -> Option<Written> {
        let real = dunce::canonicalize(file).ok();
        let same = |f: &&Path| {
            *f == file
                || f.file_name() == file.file_name()
                    && real.is_some()
                    && dunce::canonicalize(f).ok() == real
        };
        let file = self.built.files().into_iter().find(same)?;
        let doc = &self.built.doc;
        self.built.rows(file, line).find_map(|row| {
            let chain = doc.chain(&doc.path_at(row));
            let (top, n) = (chain.first()?, chain.last()?);
            let base = match top.path.strip_prefix('&') {
                Some(r) if r.starts_with('{') => r.trim_matches(['{', '}']).to_string(),
                Some(l) => self.merged.find_label(l)?.path.clone(),
                None => top.path.clone(),
            };
            let path = format!("{base}{}", &n.path[top.path.len()..]).replace("//", "/");
            let prop = n.props.iter().find(|p| p.row <= row && row <= p.end_row);
            Some(Written {
                node: self.merged.find_path(&path)?.path.clone(),
                property: prop.map(|p| p.name.clone()),
            })
        })
    }
}

/// The files whose change on disk reloads, with their modification times. A build writes them
/// over a while, so a change seen in back-to-back looks waits for a look that finds them still.
#[derive(Default)]
pub struct Watch {
    files: Vec<(PathBuf, Option<SystemTime>)>,
    /// When the files were last looked at.
    looked: Option<Instant>,
    /// The last look found a change, and the file of a change found right after it.
    stirred: bool,
    held: Option<PathBuf>,
}

impl Watch {
    /// Watch `files` too, from how they are now, also those watched already.
    pub fn add(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        for f in files {
            self.files.retain(|(w, _)| *w != f);
            let stamp = mtime(&f);
            self.files.push((f, stamp));
        }
    }

    /// Whether the files are due for a look: they are looked at about once a second.
    pub fn due(&self) -> bool {
        self.looked
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
    }

    /// The file to reload for: the first one changed since the last look, unless the look before
    /// found a change too; then the first of those once a look finds the files still.
    pub fn look(&mut self) -> Option<PathBuf> {
        self.looked = Some(Instant::now());
        let mut first = None;
        for (file, stamp) in &mut self.files {
            let now = mtime(file);
            if now != *stamp {
                *stamp = now;
                first = first.or(Some(file.clone()));
            }
        }
        match (std::mem::replace(&mut self.stirred, first.is_some()), first) {
            (true, Some(f)) => {
                self.held = self.held.take().or(Some(f));
                None
            }
            (false, Some(f)) => Some(f),
            (_, None) => self.held.take(),
        }
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// What a source line writes: the path of a node of the merged tree, and the property when the
/// line holds one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub node: String,
    pub property: Option<String>,
}

/// The `"key" "value"` lines of an `edt.pickle.cmake`.
fn cmake_file(text: &str) -> BTreeMap<String, String> {
    let line = |l: &str| {
        let (k, v) = l.trim().strip_prefix('"')?.split_once("\" ")?;
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(v);
        Some((k.into(), v.replace("\\\"", "\"").replace("\\\\", "\\")))
    };
    text.lines().filter_map(line).collect()
}

impl Scan {
    /// Scan the build's sources and objects.
    pub fn index(&self) -> Result<Index, String> {
        Index::new(&self.dir, &self.base, Some(&self.app)).map_err(|e| format!("{e:#}"))
    }

    /// Scan the build's Kconfig files.
    pub fn kconfig(&self) -> Result<kconfig::Index, String> {
        kconfig::Index::new(&self.dir, &self.base, Some(&self.app)).map_err(|e| format!("{e:#}"))
    }
}

impl Slow {
    /// Run dtc, then explain the build log of a project without a build; `send` gets each result
    /// as it is done.
    pub fn run(self, mut send: impl FnMut(Done)) {
        let doc = source::parse(&self.text);
        send(Done::Dtc(
            check::dtc(&doc, &self.text).map_err(|e| format!("{e:#}")),
        ));
        let Some(log) = self.log else { return };
        // Without a build next to the log, the errors are checked against the open file.
        let mut ctx = explain::Context::load(&self.dir);
        if ctx.doc.nodes.is_empty() {
            ctx.labels = doc.walk().flat_map(|n| n.labels.clone()).collect();
            (ctx.doc, ctx.dts, ctx.root) = (doc, self.dts, self.root);
        }
        let found = fs::read(&log)
            .map(|b| explain::explain(&String::from_utf8_lossy(&b), &ctx))
            .map_err(|e| format!("{}: {e}", crate::slashed(&log)));
        send(Done::Log(found));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A devicetree file opened alone, with `bindings` (file name, text) in its Zephyr tree.
    fn alone(name: &str, dts: &str, bindings: &[(&str, &str)]) -> (PathBuf, Project) {
        let dir =
            std::env::temp_dir().join(format!("{}-{name}-{}", crate::NAME, std::process::id()));
        let yaml = dir.join("zephyr/dts/bindings");
        fs::create_dir_all(&yaml).unwrap();
        for (file, text) in bindings {
            fs::write(yaml.join(file), text).unwrap();
        }
        fs::write(dir.join("board.dts"), dts).unwrap();
        let cfg = config::Zephyr {
            base: Some(dir.join("zephyr")),
            workspace: None,
        };
        let p = Project::open(&dir.join("board.dts"), None, &cfg).unwrap();
        (dir, p)
    }

    /// A sensor on an SPI controller has the SPI variant of its binding, as the checks pick it.
    #[test]
    fn binding_by_bus() {
        let ctrl = "compatible: \"vnd,ctrl\"\nbus: spi\n";
        let i2c = "compatible: \"vnd,sensor\"\non-bus: i2c\n";
        let spi = "compatible: \"vnd,sensor\"\non-bus: spi\n";
        let dts = "/dts-v1/;\n/ {\n spi {\n  compatible = \"vnd,ctrl\";\n  \
                   s@0 { compatible = \"vnd,sensor\"; reg = <0>; };\n };\n};\n";
        let files = [
            ("vnd,ctrl.yaml", ctrl),
            ("vnd,sensor-i2c.yaml", i2c),
            ("vnd,sensor-spi.yaml", spi),
        ];
        let (dir, p) = alone("by-bus", dts, &files);
        let b = p.node_binding(p.merged.find_path("/spi/s@0").unwrap());
        fs::remove_dir_all(&dir).unwrap();
        assert!(b.unwrap().path.ends_with("vnd,sensor-spi.yaml"));
    }

    /// Files and the checks give each node the same binding, `required` naming it in the checks.
    fn same_binding(name: &str, dts: &str, files: &[(&str, &str)], want: &[(&str, &str)]) {
        let (dir, mut p) = alone(name, dts, files);
        p.check();
        let node = |path| p.node_binding(p.merged.find_path(path).unwrap());
        let got: Vec<_> = want.iter().map(|(path, _)| node(path)).collect();
        fs::remove_dir_all(&dir).unwrap();
        for ((path, file), b) in want.iter().zip(got) {
            let b = b.unwrap_or_else(|| panic!("{path}: no binding"));
            assert!(b.path.ends_with(file), "{path}: {}", b.path.display());
            let missing = (p.checks.iter())
                .find(|q| &q.node == path && q.message.contains("missing required"));
            let missing = missing.unwrap_or_else(|| panic!("{path}: {:?}", p.checks));
            assert!(missing.message.contains(file), "{}", missing.message);
        }
    }

    /// A compatible with only a binding for another bus gives way to the next one.
    #[test]
    fn binding_skips_other_bus_compatible() {
        let ctrl = "compatible: \"vnd,ctrl\"\nbus: i2c\n";
        let exp = "compatible: \"t,exp\"\non-bus: spi\n\
                   properties:\n  e:\n    type: int\n    required: true\n";
        let generic = "compatible: \"t,generic\"\n\
                       properties:\n  g:\n    type: int\n    required: true\n";
        let dts = "/dts-v1/;\n/ {\n i2c {\n  compatible = \"vnd,ctrl\";\n  \
                   s@0 { compatible = \"t,exp\", \"t,generic\"; reg = <0>; };\n };\n};\n";
        let files = [
            ("vnd,ctrl.yaml", ctrl),
            ("t,exp.yaml", exp),
            ("t,generic.yaml", generic),
        ];
        same_binding(
            "compat-list",
            dts,
            &files,
            &[("/i2c/s@0", "t,generic.yaml")],
        );
    }

    /// One compatible on two buses has each bus's binding.
    #[test]
    fn binding_per_node_bus() {
        let spi = "compatible: \"vnd,spi\"\nbus: spi\n";
        let i2c = "compatible: \"vnd,i2c\"\nbus: i2c\n";
        let on = |bus: &str| {
            format!(
                "compatible: \"vnd,sensor\"\non-bus: {bus}\n\
                 properties:\n  {bus}-p:\n    type: int\n    required: true\n"
            )
        };
        let (on_spi, on_i2c) = (on("spi"), on("i2c"));
        let dts = "/dts-v1/;\n/ {\n spi {\n  compatible = \"vnd,spi\";\n  \
                   s@0 { compatible = \"vnd,sensor\"; reg = <0>; };\n };\n \
                   i2c {\n  compatible = \"vnd,i2c\";\n  \
                   s@0 { compatible = \"vnd,sensor\"; reg = <0>; };\n };\n};\n";
        let files = [
            ("vnd,spi.yaml", spi),
            ("vnd,i2c.yaml", i2c),
            ("vnd,sensor-spi.yaml", on_spi.as_str()),
            ("vnd,sensor-i2c.yaml", on_i2c.as_str()),
        ];
        let want = [
            ("/spi/s@0", "vnd,sensor-spi.yaml"),
            ("/i2c/s@0", "vnd,sensor-i2c.yaml"),
        ];
        same_binding("two-buses", dts, &files, &want);
    }

    /// A binding added after the start counts once the tree is read again.
    #[test]
    fn reload_reads_new_bindings() {
        let dts = "/dts-v1/;\n/ {\n n { compatible = \"vnd,new\"; };\n};\n";
        let (dir, mut p) = alone("reload", dts, &[("other.yaml", "compatible: \"vnd,x\"\n")]);
        assert!(p.binding_of("vnd,new").is_none());
        let yaml = dir.join("zephyr/dts/bindings/vnd,new.yaml");
        fs::write(yaml, "compatible: \"vnd,new\"\n").unwrap();
        p.reload().unwrap();
        p.check();
        let found = p.binding_of("vnd,new");
        fs::remove_dir_all(&dir).unwrap();
        assert!(found.is_some());
        assert!(
            !p.checks.iter().any(|q| q.kind == Check::Binding),
            "{:?}",
            p.checks
        );
    }

    /// A line maps to the node it writes, and the property on it; a `&label` block to the node
    /// with that label; a line outside every block to nothing.
    #[test]
    fn line_to_node() {
        let dts =
            "/dts-v1/;\n/ {\n n: n {\n  a = <1>;\n };\n};\n\n&n {\n b = \"x\",\n     \"y\";\n};\n";
        let (dir, p) = alone("at", dts, &[]);
        let file = dir.join("board.dts");
        let at = |line| p.at(&file, line).map(|w| (w.node, w.property));
        let got = [1, 2, 3, 4, 7, 8, 10].map(at);
        let other = p.at(&dir.join("other.dts"), 4);
        let files = p.built.files() == [dunce::canonicalize(file).unwrap()];
        fs::remove_dir_all(&dir).unwrap();
        let some = |n: &str, p: Option<&str>| Some((n.to_string(), p.map(String::from)));
        let want = [
            None,
            some("/", None),
            some("/n", None),
            some("/n", Some("a")),
            None,
            some("/n", None),
            some("/n", Some("b")),
        ];
        assert_eq!(got, want);
        assert_eq!(other, None);
        assert!(files);
    }

    /// In the tsc build, the overlay, the board's `.dts` and the SoC's `.dtsi` each write the tsc
    /// node; a comment line writes nothing.
    #[test]
    fn build_line_to_node() {
        let Some((ws, build)) = crate::build_in("tsc") else {
            return;
        };
        let p = Project::open(&build, None, &config::Zephyr::default()).unwrap();
        let z = ws.join("zephyr");
        let overlay = z.join("tests/drivers/input/tsc_keys/boards/stm32u083c_dk.overlay");
        let board = z.join("boards/st/stm32u083c_dk/stm32u083c_dk.dts");
        let soc = z.join("dts/arm/st/u0/stm32u0.dtsi");
        let at = |f: &Path, line| p.at(f, line).map(|w| (w.node, w.property));
        let tsc = |prop: Option<&str>| Some(("/soc/tsc@40024000".into(), prop.map(String::from)));
        assert_eq!(at(&overlay, 15), tsc(None));
        assert_eq!(at(&overlay, 18), tsc(Some("pinctrl-0")));
        assert_eq!(at(&overlay, 21), tsc(Some("st,pulse-generator-prescaler")));
        assert_eq!(at(&overlay, 11).unwrap().0, "/zephyr,user");
        assert_eq!(at(&board, 170), tsc(Some("pinctrl-0")));
        assert_eq!(at(&soc, 645), tsc(Some("compatible")));
        assert_eq!(at(&overlay, 2), None);
        let files = p.built.files();
        assert!(
            [&overlay, &board, &soc]
                .iter()
                .all(|f| files.contains(&f.as_path()))
        );
    }

    /// A build writes its files over a while: the first change reloads at once, one right after
    /// it waits for a look that finds the files still.
    #[test]
    fn watch_settles() {
        let dir =
            std::env::temp_dir().join(format!("{}-watch-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zephyr.dts");
        fs::write(&file, "").unwrap();
        let mut w = Watch::default();
        w.add([file.clone()]);
        let touch = |secs| {
            let f = fs::File::options().write(true).open(&file).unwrap();
            f.set_modified(SystemTime::now() + Duration::from_secs(secs))
                .unwrap();
        };
        let mut looks = vec![w.look()];
        touch(60);
        looks.push(w.look());
        touch(120);
        looks.extend([w.look(), w.look(), w.look()]);
        assert!(!w.due());
        fs::remove_dir_all(&dir).unwrap();
        let f = Some(file);
        assert_eq!(looks, [None, f.clone(), None, f, None]);
    }

    /// A reload discovers the build again: an overlay and a binding directory added to the
    /// build since the start count, and so does a build log it wrote since. A tree it read is
    /// no change for the watch.
    #[test]
    fn reload_discovers_the_build() {
        let dir = std::env::temp_dir().join(format!("{}-redo-{}", crate::NAME, std::process::id()));
        let build = dir.join("build");
        fs::create_dir_all(build.join("zephyr")).unwrap();
        fs::write(build.join("zephyr/zephyr.dts"), "/dts-v1/;\n/ { };\n").unwrap();
        let cache = format!(
            "ZEPHYR_BASE:PATH={}\nAPPLICATION_SOURCE_DIR:PATH={}\n",
            dir.join("zephyr").display(),
            dir.display()
        );
        fs::write(build.join("CMakeCache.txt"), &cache).unwrap();
        let mut p = Project::open(&dir, None, &config::Zephyr::default()).unwrap();
        let before = (
            p.build.as_ref().unwrap().overlays.len(),
            p.binding_dirs.len(),
            p.log.clone(),
        );
        let more = "DTC_OVERLAY_FILE:STRING=app.overlay\nCACHED_DTS_ROOT_BINDINGS:STRING=/m/dts/bindings\n";
        fs::write(build.join("CMakeCache.txt"), cache + more).unwrap();
        fs::write(build.join("build.log"), "").unwrap();
        let tree = fs::File::options()
            .write(true)
            .open(build.join("zephyr/zephyr.dts"));
        (tree
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(60)))
        .unwrap();
        p.reload().unwrap();
        let again = p.watch.look();
        let b = p.build.clone().unwrap();
        let log = p.log.clone();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(before, (0, 1, None));
        assert_eq!(b.overlays, [b.app_dir.join("app.overlay")]);
        assert_eq!(p.binding_dirs[0], Path::new("/m/dts/bindings"));
        assert_eq!(log, Some(b.dir.join("build.log")));
        assert_eq!(again, None);
    }

    /// A binding file that does not load is a problem that names the file and why.
    #[test]
    fn broken_binding_is_a_problem() {
        let dts = "/dts-v1/;\n/ {\n n { compatible = \"vnd,bad\"; };\n};\n";
        let bad =
            "compatible: \"vnd,bad\"\nproperties:\n  foo:\n    type: int\n    required: maybe\n";
        let (dir, mut p) = alone("broken", dts, &[("vnd,bad.yaml", bad)]);
        p.check();
        fs::remove_dir_all(&dir).unwrap();
        let found = p.checks.iter().find(|q| q.message.contains("vnd,bad.yaml"));
        let found = found.unwrap_or_else(|| panic!("{:?}", p.checks));
        assert_eq!((found.node.as_str(), found.kind), ("/n", Check::Binding));
        assert!(found.message.contains("required"), "{}", found.message);
    }

    /// uart136 points at the disabled fll16m only for its frequency: the warning becomes a note.
    #[test]
    fn unused_reference_is_a_note() {
        let Some((_, build)) = crate::big_build("nrf54h20dk-all") else {
            return;
        };
        let mut p = Project::open(&build, None, &config::Zephyr::default()).unwrap();
        p.scan();
        p.check();
        let of = |node: &str| {
            let found = p.checks.iter().find(|q| {
                q.kind == Check::Reference && q.node.ends_with(node) && q.message.contains("fll16m")
            });
            found.map(|q| q.severity)
        };
        assert_eq!(of("uart@9d5000"), Some(Severity::Note));
    }

    /// No compiled code of the H5 build takes the disabled crc that zephyr,crc names.
    #[test]
    fn unused_chosen_is_a_note() {
        let Some((_, build)) = crate::big_build("stm32h5f5j_dk-all") else {
            return;
        };
        let mut p = Project::open(&build, None, &config::Zephyr::default()).unwrap();
        p.scan();
        p.check();
        let crc = p.checks.iter().find(|q| q.message.contains("zephyr,crc"));
        assert_eq!(crc.map(|q| q.severity), Some(Severity::Note));
    }
}
