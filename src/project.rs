//! A Zephyr build, a kernel build, or a devicetree file opened alone, as dtective reads it: the
//! merged tree, the files that build it, the bindings, the build's scans and what the checks
//! found. The TUI and the command line both start here.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use indexmap::IndexMap;

use crate::binding::{self, Binding};
use crate::blob::{self, Blob};
use crate::build::{self, Build};
use crate::check::{self, Check, Edit, Problem, Severity};
use crate::config;
use crate::conflict::{self, Claim};
use crate::dtc;
use crate::effect;
use crate::explain::{self, Explained};
use crate::kconfig;
use crate::kernel::{self, Kernel};
use crate::kind;
use crate::linux_binding;
use crate::live::{self, Live};
use crate::source::{self, Built, Doc, Node, Property, squash};
use crate::usage::{self, How, Index, Use};

pub struct Project {
    /// Where the tree comes from.
    pub tree: Tree,
    /// What surrounds the tree.
    pub context: Context,
    /// Why a kernel tree is read from its blob, without its origins.
    pub no_origins: Option<String>,
    /// The directory or file opened, which a reload discovers the build from again.
    opened: PathBuf,
    /// The files whose change on disk reloads.
    pub watch: Watch,
    /// West workspace: origin comment paths are relative to it.
    pub root: Option<PathBuf>,
    pub binding_dirs: Vec<PathBuf>,
    /// The merged `zephyr.dts`, the `.dtb` of a kernel build, or the file opened alone.
    pub dts: PathBuf,
    pub merged_text: String,
    /// The tree's document.
    pub merged: Doc,
    /// A blob's phandles with the path of each one's node, and its `__symbols__` labels with
    /// the path each names; empty for a tree read from source, but for the phandles of an old
    /// dtc's annotated text, which prints them as numbers.
    pub phandles: HashMap<u32, String>,
    pub symbols: IndexMap<String, String>,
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
    /// dt-validate's messages on a kernel build's blob, else the line that says why it did not
    /// run; `None` while it runs, and on a tree it does not check ([`Project::validates`]).
    pub schema: Option<Result<Vec<Problem>, String>>,
    pub explained: Option<Result<Vec<Explained>, String>>,
    /// The lines of a kernel log that name no node of the tree, which [`crate::dmesg`] counts.
    pub unmatched: usize,
    kinds: OnceCell<HashMap<String, kind::Kind>>,
    /// Nordic pin function names, read once from the build's Zephyr tree.
    functions: OnceCell<HashMap<u64, String>>,
    /// What CMake's `dt_*` functions read, see [`Project::cmake`].
    cmake: OnceCell<BTreeMap<String, String>>,
    /// Source files read for their blocks and values as written; `None` when one does not read.
    written: RefCell<HashMap<PathBuf, Option<(String, Doc)>>>,
    /// The kernel bindings of the tree's compatibles, read when first asked for, or after
    /// [`Project::binding_scan`] when they land.
    linux: OnceCell<linux_binding::Bindings>,
    /// Whether the kernel bindings are scanned on another thread: none until they land.
    later: bool,
    /// A kernel build's compiled drivers: `None` until scanned.
    pub drivers: Option<Result<std::sync::Arc<crate::linux_used::Drivers>, String>>,
    /// The live tree the tree is a snapshot of: read over ssh or from this system.
    pub live: Option<Live>,
}

/// Where a tree comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tree {
    /// Devicetree source: Zephyr's merged `zephyr.dts`, origins in its comments, or a file
    /// opened alone.
    Dts,
    /// dtc's annotated text (`dtc -T -T`) of a kernel build's `.dtb`, origins in its comments.
    Annotated,
    /// A flattened devicetree blob, without origins.
    Blob,
}

/// What surrounds a tree.
#[derive(Debug, Clone)]
// On Windows, Build is slightly over clippy's variant-size threshold compared to Kernel.
#[allow(clippy::large_enum_variant)]
pub enum Context {
    Zephyr(Build),
    Kernel(Kernel),
    /// A file opened alone.
    Alone,
}

/// Where the tree for `arg` comes from and what surrounds it: a Zephyr build or application
/// directory, a `.dtb` in a kernel build, a blob alone, or a source file alone. A kernel build
/// directory given alone is an error that lists its devicetrees.
pub fn locate(arg: &Path) -> Result<(Tree, PathBuf, Context)> {
    if arg.is_file() {
        return Ok(match kernel::is_blob(arg) {
            true => match kernel::of(arg) {
                Some(k) => (Tree::Annotated, arg.into(), Context::Kernel(k)),
                None => (Tree::Blob, arg.into(), Context::Alone),
            },
            false if arg.extension().is_some_and(|e| e == "dtb") => {
                bail!("{}: not a devicetree blob", crate::slashed(arg))
            }
            false => (Tree::Dts, arg.into(), Context::Alone),
        });
    }
    if let Some(k) = kernel::at(arg) {
        let shown = crate::slashed(arg);
        let all = kernel::dtbs(&k);
        if all.is_empty() {
            bail!(
                "{shown}: this kernel build has no devicetree built yet; build them with the make \
                 line that configured it, then open one:\n  {}",
                kernel::make(&k, "dtbs")
            );
        }
        let all: Vec<String> = all
            .iter()
            .map(|d| format!("  {}", crate::slashed(d)))
            .collect();
        bail!(
            "{shown}: a kernel build; open one of its devicetrees:\n{}",
            all.join("\n")
        );
    }
    let b = build::discover(arg)?;
    Ok((Tree::Dts, b.dts.clone(), Context::Zephyr(b)))
}

/// Whether `arg` is for the commands that read Zephyr builds only: not a blob, nor a kernel
/// build directory or one inside it.
pub fn for_zephyr(arg: &Path) -> bool {
    if live::source(arg).is_some() {
        return false;
    }
    let abs = dunce::canonicalize(arg).unwrap_or_else(|_| arg.into());
    !kernel::is_blob(arg) && abs.ancestors().all(|d| kernel::at(d).is_none())
}

/// The tree at `path` read as `tree`: its text and parse, with a blob's phandles and labels; a
/// kernel tree whose annotated text cannot be read is read from its blob, with why.
fn read(tree: Tree, path: &Path, context: &Context) -> Result<Read> {
    let shown = || crate::slashed(path);
    let blob = || {
        let b = blob::read(&fs::read(path).with_context(shown)?).with_context(shown)?;
        anyhow::Ok(refer(b, context, None))
    };
    let text = |doc: Doc, text: String| Blob {
        text,
        doc,
        ..Blob::default()
    };
    Ok(match (tree, context) {
        (Tree::Dts, _) => {
            let t = fs::read_to_string(path).with_context(shown)?;
            (Tree::Dts, text(source::parse(&t), t), None, None)
        }
        (Tree::Annotated, Context::Kernel(k)) => match dtc::annotated(path, &k.dir, &k.source) {
            Ok(t) => {
                let mut b = text(dtc::read(&t, &k.dir), t);
                if (b.doc.walk()).any(|n| n.props.iter().any(|p| !p.refs().is_empty())) {
                    return Ok((Tree::Annotated, b, None, None));
                }
                // An old dtc, such as Linux 5.10's, prints phandles as numbers: they are written
                // as references, as a blob's are, and the phandles kept.
                let phandle =
                    |n: &Node| binding::num(n, "phandle").or(binding::num(n, "linux,phandle"));
                b.phandles = (b.doc.walk())
                    .filter_map(|n| Some((u32::try_from(phandle(n)?).ok()?, n.path.clone())))
                    .collect();
                let (mut b, bindings) = refer(b, context, None);
                b.doc = dtc::read(&b.text, &k.dir);
                (Tree::Annotated, b, None, bindings)
            }
            Err(e) => {
                let (b, bindings) = blob().map_err(|b| anyhow::anyhow!("{e}; as a blob: {b:#}"))?;
                (Tree::Blob, b, Some(e.to_string()), bindings)
            }
        },
        _ => {
            let (b, bindings) = blob()?;
            (Tree::Blob, b, None, bindings)
        }
    })
}

/// Blob `b` with its phandles written as references, typed by the kernel bindings of its
/// compatibles when `context` is a kernel build's; also those bindings, so a tree scans them once.
/// The bindings `old` of the tree read before are kept when they cover its compatibles.
fn refer(
    mut b: Blob,
    context: &Context,
    old: Option<linux_binding::Bindings>,
) -> (Blob, Option<linux_binding::Bindings>) {
    let bindings = match context {
        Context::Kernel(k) => {
            let all: Vec<&str> = b.doc.walk().flat_map(Node::compatibles).collect();
            let old = old.filter(|o| o.covers(&all));
            Some(old.unwrap_or_else(|| linux_binding::scan(&k.source, &all)))
        }
        _ => None,
    };
    b.refer(None, bindings.as_ref());
    (b, bindings)
}

/// The kinds of a kernel tree's nodes, from the folders of their schemas in `b`, the kernel
/// bindings; the root, which the board's schema names, has none.
fn kernel_kinds(doc: &Doc, b: Option<&linux_binding::Bindings>) -> HashMap<String, kind::Kind> {
    let binding = |c: &str| Some(b?.own(c)?.binding.clone());
    let mut kinds = kind::kinds(doc, &|c| b?.folder(c), &binding, None, true);
    kinds.remove("/");
    kinds
}

/// A tree as [`read`] gives it: how it was read, the tree, why a kernel tree has no origins, and
/// the kernel bindings scanned to read a blob's references.
type Read = (Tree, Blob, Option<String>, Option<linux_binding::Bindings>);

/// What dtc and the build log need, owned, so that they can run on another thread.
pub struct Slow {
    text: String,
    /// The dtc to check `text` with and its warning flags.
    dtc: (PathBuf, Vec<String>),
    /// Whether the tree is Zephyr's, which dtc's problems name.
    zephyr: bool,
    /// The blob `text` was read from, which dtc checks in its place.
    blob: Option<PathBuf>,
    log: Option<PathBuf>,
    dir: PathBuf,
    dts: PathBuf,
    root: PathBuf,
    /// A live tree's blob, which dtc checks from a file of its own.
    fdt: Option<Vec<u8>>,
    /// How dt-validate checks a kernel build's blob.
    schema: Option<crate::schema::Validate>,
}

/// What [`Slow::run`] and the two halves of [`Scan`] give, one at a time, for [`Project::take`].
#[expect(clippy::large_enum_variant, reason = "one of each per scan or check")]
pub enum Done {
    Dtc(Result<Vec<Problem>, String>),
    Schema(Result<Vec<Problem>, String>),
    Log(Result<Vec<Explained>, String>),
    Index(Result<Index, String>),
    Kconfig(Result<kconfig::Index, String>),
    Drivers(Result<std::sync::Arc<crate::linux_used::Drivers>, String>),
    Bindings(linux_binding::Bindings),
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
    /// A build or application directory opens the merged tree, a `.dtb` in a kernel build that
    /// build's tree; a file opens alone. `log` is a build log to explain, else the build
    /// directory's `build.log` when there is one. The build is not scanned and not checked yet.
    pub fn open(arg: &Path, log: Option<PathBuf>, cfg: &config::Zephyr) -> Result<Self> {
        // A live tree, `ssh:HOST` or /sys/firmware/fdt, is its snapshot's blob alone.
        let live = live::source(arg).map(Live::read).transpose()?;
        let arg = match &live {
            Some(_) => PathBuf::from(live::FDT),
            None => dunce::canonicalize(arg).with_context(|| crate::slashed(arg))?,
        };
        let (tree, dts, context) = match &live {
            Some(_) => (Tree::Blob, arg.clone(), Context::Alone),
            None => locate(&arg)?,
        };
        let (tree, b, no_origins, linux) = match &live {
            Some(l) => (Tree::Blob, refer(l.blob()?, &context, None).0, None, None),
            None => read(tree, &dts, &context)?,
        };
        let build = match &context {
            Context::Zephyr(b) => Some(b),
            _ => None,
        };
        let root = match &context {
            Context::Kernel(k) => Some(k.source.clone()),
            _ if tree == Tree::Blob => None,
            _ => (cfg.workspace.clone())
                .or_else(|| build?.west_root.clone())
                .or_else(|| Some(dts.ancestors().find(|d| d.join(".west").is_dir())?.into())),
        };
        let binding_dirs = match &context {
            Context::Zephyr(b) => b.binding_dirs.clone(),
            _ if tree != Tree::Dts => Vec::new(),
            _ => (cfg.base.clone())
                .or_else(|| Some(root.as_ref()?.join("zephyr")))
                .map(|b| vec![b.join("dts/bindings")])
                .unwrap_or_default(),
        };
        let saved = build.map(|b| b.dir.join("build.log"));
        let mut p = Project {
            opened: arg,
            watch: Watch::default(),
            binding_index: binding::Index::new(&binding_dirs),
            stale: build.map_or(0, |b| build::stale(b).len()),
            log: log.or(saved.filter(|l| l.is_file())),
            merged: b.doc,
            merged_text: b.text,
            phandles: b.phandles,
            symbols: b.symbols,
            built: Built::default(),
            base: cfg.base.clone(),
            tree,
            context,
            no_origins,
            root,
            binding_dirs,
            dts,
            bindings: OnceCell::new(),
            index: None,
            kconfig: None,
            checks: Vec::new(),
            dtc: None,
            schema: None,
            explained: None,
            unmatched: 0,
            kinds: OnceCell::new(),
            functions: OnceCell::new(),
            cmake: OnceCell::new(),
            written: RefCell::default(),
            linux: linux.map_or_else(OnceCell::new, OnceCell::from),
            later: false,
            drivers: None,
            live,
        };
        p.read_built();
        p.watch.add(p.inputs());
        Ok(p)
    }

    /// Live tree `l` in the context of the kernel build `dtb` is in: the build's bindings, drivers
    /// and labels on the live tree's nodes.
    pub fn with_live(mut l: Live, dtb: &Path, cfg: &config::Zephyr) -> Result<Self> {
        let mut p = Project::open(dtb, None, cfg)?;
        if !matches!(p.context, Context::Kernel(_)) {
            bail!(
                "--build beside {} takes a .dtb in a kernel build: {} is not one",
                l.source,
                crate::slashed(dtb)
            );
        }
        let labelled = p.merged.walk().filter(|n| !n.labels.is_empty());
        l.labels = labelled
            .map(|n| (n.path.clone(), n.labels.clone()))
            .collect();
        l.build = Some(p.dts.clone());
        let (b, linux) = refer(l.blob()?, &p.context, None);
        (p.merged, p.merged_text, p.phandles, p.symbols) = (b.doc, b.text, b.phandles, b.symbols);
        (p.tree, p.no_origins, p.dts, p.live) = (Tree::Blob, None, live::FDT.into(), Some(l));
        (p.bindings, p.kinds, p.cmake) = (OnceCell::new(), OnceCell::new(), OnceCell::new());
        p.linux = linux.map_or_else(OnceCell::new, OnceCell::from);
        p.watch = Watch::default();
        p.read_built();
        Ok(p)
    }

    /// The live tree, when no kernel build gives it context.
    pub fn live_alone(&self) -> Option<&Live> {
        self.live
            .as_ref()
            .filter(|_| !matches!(self.context, Context::Kernel(_)))
    }

    /// The Zephyr build, when the tree is one's.
    pub fn build(&self) -> Option<&Build> {
        match &self.context {
            Context::Zephyr(b) => Some(b),
            _ => None,
        }
    }

    /// Whether Zephyr's checks and tools apply: the tree is devicetree source, of a Zephyr build
    /// or opened alone, not a kernel's or a blob.
    pub fn zephyr(&self) -> bool {
        self.tree == Tree::Dts
    }

    /// What `--json` reports name the tree in their `tree` field: `zephyr` for a Zephyr build,
    /// `linux` for a kernel build, `dts` for a source file alone and `dtb` for a blob alone.
    pub fn tree_kind(&self) -> &'static str {
        match (&self.context, self.tree) {
            (Context::Zephyr(_), _) => "zephyr",
            (Context::Kernel(_), _) => "linux",
            (Context::Alone, Tree::Blob) => "dtb",
            (Context::Alone, _) => "dts",
        }
    }

    /// The preprocessed source: a Zephyr build's `zephyr.dts.pre`, a kernel build's
    /// `.<name>.dtb.dts.tmp` with the files dtc's `/include/` reads (for a live tree, its
    /// `--build` `.dtb`'s), else the merged text as the one file.
    fn read_built(&mut self) {
        let read = |p: PathBuf| fs::read_to_string(p).ok();
        let pre = match &self.context {
            Context::Zephyr(b) => read(b.dir.join("zephyr/zephyr.dts.pre")),
            Context::Kernel(k) => {
                let dtb = self
                    .live
                    .as_ref()
                    .and_then(|l| l.build.as_deref())
                    .unwrap_or(&self.dts);
                read(dtc::preprocessed(dtb)).map(|t| dtc::include(&t, dtb, &k.dir, &k.source))
            }
            Context::Alone => None,
        };
        self.built = match pre {
            Some(t) => Built::new(&t, &self.dts),
            None if self.live.is_some() => Built::default(),
            None => Built::new(&self.merged_text, &self.dts),
        };
        self.written = RefCell::default();
    }

    /// Discover the build again and read the merged tree and the files that build it, and say
    /// which nodes the new tree changed; an error leaves the old tree.
    pub fn reload(&mut self) -> Result<HashSet<String>, String> {
        if let Context::Zephyr(old) = &self.context {
            let b = build::discover(&self.opened).map_err(|e| format!("{e:#}"))?;
            let saved = |b: &Build| b.dir.join("build.log");
            // A log the build wrote follows the build; one given at the start stays.
            let given = self.log.take().filter(|l| *l != saved(old));
            self.log = given.or(Some(saved(&b)).filter(|l| l.is_file()));
            (self.dts, self.binding_dirs) = (b.dts.clone(), b.binding_dirs.clone());
            self.stale = build::stale(&b).len();
            self.context = Context::Zephyr(b);
        }
        // Stamped before they are read, so a change made while reading is seen again.
        self.watch.add(self.inputs());
        // A kernel tree read from its blob tries its annotated text again.
        let tree = match self.context {
            Context::Kernel(_) => Tree::Annotated,
            _ => self.tree,
        };
        let again = match &mut self.live {
            Some(l) => (l.reread().and_then(|_| l.blob())).map(|b| {
                let (b, linux) = refer(b, &self.context, self.linux.take());
                (Tree::Blob, b, None, linux)
            }),
            None => read(tree, &self.dts, &self.context),
        };
        let changed = again.map(|(tree, b, why, linux)| {
            let old = std::mem::replace(&mut self.merged, b.doc);
            (self.tree, self.merged_text, self.no_origins) = (tree, b.text, why);
            (self.phandles, self.symbols) = (b.phandles, b.symbols);
            self.linux = linux.map_or_else(OnceCell::new, OnceCell::from);
            self.merged.changed(&old)
        });
        (self.kinds, self.cmake) = (OnceCell::new(), OnceCell::new());
        self.boot();
        self.binding_index = binding::Index::new(&self.binding_dirs);
        self.bindings = OnceCell::new();
        self.read_built();
        changed.map_err(|e| format!("{e:#}"))
    }

    /// The files a new build rewrites, which a reload reads again: the merged tree, the build
    /// log, and what the build scans read.
    pub fn inputs(&self) -> Vec<PathBuf> {
        let mut out = vec![self.dts.clone()];
        out.extend(self.log.clone());
        if let Some(b) = self.build() {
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
        let b = self.build()?;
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

    /// Check the merged tree, beyond dtc and pin conflicts only for Zephyr; dtc and the build log
    /// are left to the returned [`Slow`].
    pub fn check(&mut self) -> Slow {
        let found = match self.zephyr() {
            true => self.zephyr_checks(),
            false => self.kernel_checks(),
        };
        (self.checks, self.dtc, self.explained) = (found, None, None);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let schema = match &self.context {
            Context::Kernel(k) if self.validates() => {
                Some(crate::schema::validate(k, &self.dts, &path))
            }
            _ => None,
        };
        self.schema = schema.clone().and_then(Result::err).map(Err);
        // A kernel log is read against the tree and its pin conflicts here and now: it is quick.
        let log = match (&self.log, self.live.as_ref().and_then(|l| l.log.as_ref())) {
            _ if self.zephyr() => None,
            (Some(f), _) => Some(fs::read(f).map_err(|e| format!("{}: {e}", crate::slashed(f)))),
            (None, l) => l.map(|l| l.clone().map(String::into_bytes)),
        };
        if let Some(log) = log {
            let log = log.map(|b| String::from_utf8_lossy(&b).into_owned());
            // dt-validate's messages in a `make CHECK_DTBS=y` log, unless it checks the blob here.
            if let (Ok(text), false) = (&log, matches!(schema, Some(Ok(_)))) {
                let found = crate::schema::logged(text, self);
                self.checks.extend(found.into_iter().map(|(_, q)| q));
            }
            let found = log.map(|t| crate::dmesg::explain(&t, self));
            self.unmatched = found.as_ref().map_or(0, |f| f.1);
            self.explained = Some(found.map(|f| f.0));
        }
        let dir = match self.build() {
            Some(b) => b.dir.clone(),
            None => (self.log.as_ref())
                .and_then(|l| l.parent())
                .unwrap_or(Path::new("."))
                .into(),
        };
        // A kernel tree gets the dtc and warnings Kbuild gave it, a live tree beside one those of
        // its dtb, a live tree alone the warnings Kbuild turns off for every dtb, a blob alone
        // dtc's own.
        let built = self.live.as_ref().and_then(|l| l.build.as_deref());
        let dtc = match &self.context {
            Context::Kernel(k) => dtc::checker(built.unwrap_or(&self.dts), &k.dir),
            _ if self.zephyr() => ("dtc".into(), build::DTC_FLAGS.map(String::from).into()),
            _ if self.live.is_some() => ("dtc".into(), live::KBUILD_FLAGS.map(String::from).into()),
            _ => ("dtc".into(), Vec::new()),
        };
        // A blob's text has its phandles as numbers, and so has the annotated text of an old dtc,
        // such as Linux 5.10's: dtc's checks take them for cells that should be references, so
        // such a tree is checked as its blob.
        let numbers = self.tree == Tree::Blob || !self.phandles.is_empty();
        Slow {
            text: self.merged_text.clone(),
            dtc,
            zephyr: self.zephyr(),
            blob: numbers.then(|| self.dts.clone()),
            log: (self.log.clone()).filter(|_| self.build().is_none() && self.zephyr()),
            dir,
            dts: self.dts.clone(),
            root: self.root.clone().unwrap_or_default(),
            fdt: self.live.as_ref().map(|l| l.snap.fdt.clone()),
            schema: schema.and_then(Result::ok),
        }
    }

    /// Whether dt-validate checks the tree: a kernel build's, not a live tree's.
    pub fn validates(&self) -> bool {
        matches!(self.context, Context::Kernel(_)) && self.live.is_none()
    }

    /// The checks of a Zephyr tree: bindings, references, pin conflicts, writes that do nothing
    /// and devices not ready.
    fn zephyr_checks(&self) -> Vec<Problem> {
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
        if let (Some(b), Some(root)) = (self.build(), &self.root) {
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
        found
    }

    /// The checks of a tree that is not Zephyr's: pin conflicts, suppliers that are not okay,
    /// and, with the sources, overlapping registers and a board's writes that have no effect.
    fn kernel_checks(&self) -> Vec<Problem> {
        let mut found = conflict::pins(&self.merged, &self.claims(), true);
        found.extend(check::suppliers(&self.merged));
        if self.tree == Tree::Annotated {
            found.extend(conflict::registers(&self.merged, true));
            found.extend(effect::kernel_writes(&self.built, &self.merged));
        }
        found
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
            (self.build(), &self.log, &self.index, &self.kconfig)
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
            Done::Schema(r) => self.schema = Some(r),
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
            Done::Drivers(r) => {
                self.drivers = Some(r);
                self.boot();
            }
            Done::Bindings(b) => (self.linux, self.kinds) = (OnceCell::from(b), OnceCell::new()),
        }
    }

    /// Mark the live tree's nodes that its kernel build's code sets up at boot.
    fn boot(&mut self) {
        if let (Some(Ok(d)), Some(l)) = (&self.drivers, &mut self.live) {
            l.boot = d.set_up_at_boot(&self.merged);
        }
    }

    /// The overlay a fix goes to, relative to the workspace.
    fn overlay(&self) -> PathBuf {
        let o = self.build().map_or(self.dts.clone(), build::edit_overlay);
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
        if let (Context::Zephyr(b), Some(root)) = (&self.context, &self.root) {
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
        if index.lto {
            return;
        }
        for p in found.iter_mut().filter(|p| p.kind == Check::Reference) {
            let Some(Edit::Enable(dep)) = &p.edit else {
                continue;
            };
            let named = matches!(p.node.as_str(), "/chosen" | "/aliases");
            let why = if named && !index.partial && !index.referenced(dep) {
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

    /// The log as the Problems panel names it: its file, else a live tree's `dmesg`.
    pub fn log_name(&self) -> String {
        self.log.as_deref().map_or("dmesg".into(), |l| self.rel(l))
    }

    /// The checks' problems, dtc's and dt-validate's.
    pub fn all_problems(&self) -> impl Iterator<Item = &Problem> {
        let dtc = self.dtc.iter().flatten().flatten();
        self.checks
            .iter()
            .chain(dtc)
            .chain(self.schema.iter().flatten().flatten())
    }

    pub fn index(&self) -> Option<&Index> {
        self.index.as_ref()?.as_ref().ok()
    }

    /// What CMake's `dt_*` functions read, by key as the build's `edt.pickle.cmake` writes it:
    /// `DT_PROP|/soc/serial@40004400|reg` is `1073759232;1024`. Empty without that file.
    pub fn cmake(&self) -> &BTreeMap<String, String> {
        self.cmake.get_or_init(|| {
            let file = self.build().map(|b| b.dir.join("zephyr/edt.pickle.cmake"));
            (file.and_then(|f| fs::read_to_string(f).ok()))
                .map_or_else(BTreeMap::new, |t| cmake_file(&t))
        })
    }

    /// The Kconfig index for `n`, else why there is none.
    pub fn kconfig_for(&self, n: &Node) -> Result<&kconfig::Index, Note> {
        if let Some(l) = self.live_alone() {
            return Err(Note::new(l.kconfig_note()));
        }
        match &self.kconfig {
            _ if self.build().is_none() => Err(Note::new(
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

    /// The kernel bindings of the tree's compatibles, from the kernel source tree; `None` for a
    /// tree without one or a source tree without a bindings directory.
    pub fn linux_bindings(&self) -> Option<&linux_binding::Bindings> {
        let Context::Kernel(k) = &self.context else {
            return None;
        };
        let b = match self.later {
            true => self.linux.get()?,
            false => self.linux.get_or_init(|| {
                let all: Vec<&str> = self.merged.walk().flat_map(Node::compatibles).collect();
                linux_binding::scan(&k.source, &all)
            }),
        };
        (!b.root.as_os_str().is_empty()).then_some(b)
    }

    /// The scan of the kernel bindings to run on another thread, for [`Done::Bindings`], when
    /// the tree has a kernel build and they are not read yet. From the first call on,
    /// [`Project::linux_bindings`] gives none until they land, so the explorer's first frame
    /// does not wait for them.
    pub fn binding_scan(&mut self) -> Option<impl FnOnce() -> Done + Send + 'static> {
        let Context::Kernel(k) = &self.context else {
            return None;
        };
        self.later = true;
        if self.linux.get().is_some() {
            return None;
        }
        let source = k.source.clone();
        let all = self.merged.walk().flat_map(Node::compatibles);
        let all: Vec<String> = all.map(String::from).collect();
        Some(move || {
            let all: Vec<&str> = all.iter().map(String::as_str).collect();
            Done::Bindings(linux_binding::scan(&source, &all))
        })
    }

    /// Every node's kind, by path.
    pub fn kinds(&self) -> &HashMap<String, kind::Kind> {
        self.kinds.get_or_init(|| {
            if let Context::Kernel(_) = &self.context {
                return kernel_kinds(&self.merged, self.linux_bindings());
            }
            let folder = |c: &str| self.binding_index.folder(c);
            let app = self.build().map(|b| b.app_dir.as_path());
            kind::kinds(
                &self.merged,
                &folder,
                &|c| self.binding_of(c),
                app,
                !self.zephyr(),
            )
        })
    }

    /// Whether the kernel has CONFIG_GPIO_SHARED, by the running kernel's configuration, else the
    /// build's; `None` without either.
    pub fn gpio_shared(&self) -> Option<bool> {
        let live = (self.live.as_ref()).and_then(|l| l.snap.config.clone());
        let config = live.or_else(|| match &self.context {
            Context::Kernel(k) => fs::read_to_string(k.dir.join(".config")).ok(),
            _ => None,
        })?;
        Some(config.lines().any(|l| l == "CONFIG_GPIO_SHARED=y"))
    }

    /// Every pin claim, the Nordic functions read once, other functions from the macros the
    /// pinctrl files write.
    pub fn claims(&self) -> Vec<Claim<'_>> {
        let shares = self.gpio_shared();
        let functions = self.functions.get_or_init(|| match self.build() {
            Some(b) => crate::pin::nrf_functions(&b.zephyr_base),
            None => HashMap::new(),
        });
        let written = |p: &Property| {
            let o = p.origin.as_ref()?;
            self.as_written(&self.full(&o.file), o.line, &p.name)
        };
        conflict::claims(&self.merged, functions, &written, !self.zephyr(), shares)
    }

    /// The roles `/chosen` gives nodes, such as `console`, with the node's path.
    pub fn roles(&self) -> Vec<(String, String)> {
        let Some(chosen) = self.merged.find_path("/chosen") else {
            return Vec::new();
        };
        // A path may name an alias and end in options, as `stdout-path = "serial0:115200n8"`.
        let alias = |a: &str| {
            let to = self.merged.find_path("/aliases")?.prop(a)?;
            let to = to.refs().first().copied().or(to.strs().next())?;
            binding::target(&self.merged, to)
        };
        let role = |p: &Property| {
            let to = p.refs().first().copied().or(p.strs().next())?;
            let to = to.split(':').next()?;
            let n = binding::target(&self.merged, to).or_else(|| alias(to))?;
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
    /// Run dtc, then dt-validate on a kernel build's blob, then explain the build log of a project
    /// without a build; `send` gets each result as it is done.
    pub fn run(self, mut send: impl FnMut(Done)) {
        let doc = source::parse(&self.text);
        // A live tree's blob is checked from a file of its own, removed once dtc is done.
        let file = (self.fdt.as_deref()).and_then(live::TempBlob::new);
        let blob = file.as_ref().map(|f| &*f.0).or(self.blob.as_deref());
        send(Done::Dtc(
            check::dtc(
                &doc,
                &self.text,
                blob,
                &self.dtc.0,
                &self.dtc.1,
                self.zephyr,
            )
            .map_err(|e| format!("{e:#}")),
        ));
        if let Some(v) = &self.schema {
            let found = v
                .run(&doc, &self.root)
                .map_err(|e| format!("dt-validate failed: {e}"));
            send(Done::Schema(found));
        }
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

    /// A `.dtb` in a kernel build is that build's annotated tree, one alone a blob; the build
    /// directory alone lists its devicetrees, and only source text is for Zephyr. A `.dtb` that
    /// holds only the magic number does not open.
    #[test]
    fn locate_trees() {
        let dir =
            std::env::temp_dir().join(format!("{}-locate-{}", crate::NAME, std::process::id()));
        let st = dir.join("out/arch/arm64/boot/dts/st");
        fs::create_dir_all(&st).unwrap();
        let config = "#\n# Automatically generated file; DO NOT EDIT.\n# Linux/arm64 6.12 Kernel Configuration\n";
        fs::write(dir.join("out/.config"), config).unwrap();
        let magic = kernel::MAGIC;
        let (dtb, alone, dts) = (st.join("b.dtb"), dir.join("alone.dtb"), dir.join("a.dts"));
        fs::write(&dtb, magic).unwrap();
        fs::write(&alone, magic).unwrap();
        fs::write(&dts, "/dts-v1/;\n/ { };\n").unwrap();
        let kind = |p: &Path| locate(p).map(|(t, _, c)| (t, matches!(c, Context::Kernel(_))));
        let (in_build, blob) = (kind(&dtb).unwrap(), kind(&alone).unwrap());
        let (source, listed) = (kind(&dts).unwrap(), kind(&dir.join("out")).unwrap_err());
        let zephyr = [&dtb, &alone, &dts, &dir.join("out")].map(|p| for_zephyr(p));
        let opened = Project::open(&alone, None, &config::Zephyr::default()).err();
        let p = Project::open(&dts, None, &config::Zephyr::default()).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(in_build, (Tree::Annotated, true));
        assert_eq!(blob, (Tree::Blob, false));
        assert_eq!(source, (Tree::Dts, false));
        let want = format!("devicetrees:\n  {}", crate::slashed(&dtb));
        assert!(listed.to_string().ends_with(&want), "{listed}");
        assert_eq!(zephyr, [false, false, true, false]);
        assert!(format!("{:#}", opened.unwrap()).contains("not a valid devicetree blob"));
        assert_eq!((p.tree_kind(), p.zephyr()), ("dts", true));
    }

    /// A tree in a kernel build is named `linux`, gets dtc's messages only and takes its built
    /// file from the build's `.<name>.dts.tmp`. A reload reads dtc's annotated text of it, here
    /// from a stand-in for the build's dtc that prints that file; without the file it falls back
    /// to the blob with why, keeping the blob's phandles, and it reads the annotated text again
    /// on the next reload. dtc checks it with the flags of its `.cmd` file; annotated text with
    /// phandles as numbers, as an old dtc prints it, gets references and dtc checks the blob.
    #[cfg(unix)]
    #[test]
    fn kernel_tree() {
        let dts = "/dts-v1/;\n/ {\n a: a { status = \"disabled\"; };\n b { p = <&a>; };\n};\n";
        let (dir, mut p) = alone("kernel-tree", dts, &[]);
        p.check();
        assert!(
            !p.checks.is_empty(),
            "a Zephyr check finds the disabled reference"
        );
        let (out, st) = (dir.join("out"), dir.join("out/arch/arm/boot/dts/st"));
        fs::create_dir_all(&st).unwrap();
        fs::create_dir_all(out.join("scripts/dtc")).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        let dtc = out.join("scripts/dtc/dtc");
        std::os::unix::fs::symlink(fixtures.join("dtc"), &dtc).unwrap();
        let (tmp, dtb) = (st.join(".b.dtb.dts.tmp"), st.join("b.dtb"));
        let annotated = "/dts-v1/;\n/ { /* b.dts:1:3-6:1 */\n\tx: from-tmp { /* b.dts:3:2-3:20 */\n\
                         \t};\n\ty { /* b.dts:4:2-5:3 */\n\t\tp = <&x>; /* b.dts:5:3-5:12 */\n\t};\n};\n";
        fs::write(&tmp, annotated).unwrap();
        fs::copy(fixtures.join("blob/values.dtb"), &dtb).unwrap();
        let cmd = "savedcmd_b.dtb := cpp -o t b.dts ; ./scripts/dtc/dtc -o b.dtb -Wno-x t\n";
        fs::write(st.join(".b.dtb.cmd"), cmd).unwrap();
        let k = Kernel {
            dir: out.clone(),
            source: dir.clone(),
            arch: "arm".into(),
        };
        (p.tree, p.context, p.dts) = (Tree::Blob, Context::Kernel(k), dtb.clone());
        p.check();
        p.read_built();
        let built = p.built.doc.find_path("/from-tmp").is_some();
        let at = |p: &Project| {
            let n = p.merged.find_path("/from-tmp");
            let o = n.and_then(|n| n.origin.clone());
            let kept = (p.phandles.len(), p.symbols.len());
            (p.tree, p.no_origins.clone(), o, kept)
        };
        p.reload().unwrap();
        let annotated = at(&p);
        let slow = p.check();
        let checked = (slow.dtc, slow.blob);
        fs::remove_file(&tmp).unwrap();
        p.reload().unwrap();
        let blob = (p.tree, p.no_origins.clone(), p.phandles.get(&7).cloned());
        let numbers = "/dts-v1/;\n/ {\n\tfrom-tmp {\n\t\tphandle = <0x01>;\n\t};\n\ty {\n\
                       \t\tinterrupt-parent = <0x01>; /* b.dts:5:3-5:12 */\n\t};\n};\n";
        fs::write(&tmp, numbers).unwrap();
        p.reload().unwrap();
        let y = p
            .merged
            .find_path("/y")
            .and_then(|n| n.prop("interrupt-parent"));
        let y = y.map(|y| (y.refs().join(" "), y.origin.as_ref().map(|o| o.line)));
        let again = (p.tree, p.phandles.len(), y);
        let old = p.check().blob;
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!((p.tree_kind(), p.zephyr(), built), ("linux", false, true));
        assert!(p.checks.is_empty(), "{:?}", p.checks);
        let origin = source::Origin {
            file: out.join("b.dts"),
            line: 3,
        };
        assert_eq!(annotated, (Tree::Annotated, None, Some(origin), (0, 0)));
        assert_eq!(checked, ((dtc, vec!["-Wno-x".to_string()]), None));
        let (tree, why, phandle) = blob;
        assert_eq!((tree, phandle.as_deref()), (Tree::Blob, Some("/n")));
        let why = why.unwrap();
        assert!(why.ends_with(".b.dtb.dts.tmp is missing"), "{why}");
        let y = Some(("/from-tmp".to_string(), Some(5)));
        assert_eq!(again, (Tree::Annotated, 1, y));
        assert_eq!(old, Some(dtb));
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
            p.build().unwrap().overlays.len(),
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
        let b = p.build().unwrap().clone();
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

    /// A partial or LTO build does not know every compiled object's device references, so a
    /// disabled `/chosen` target stays a warning.
    #[test]
    fn partial_or_lto_build_keeps_chosen_warning() {
        let dts = "/dts-v1/;\n/ {\n\tchosen { zephyr,canbus = &can0; };\n\t\
                   can0: can@1 { status = \"disabled\"; };\n};\n";
        let (dir, mut p) = alone("soften-partial", dts, &[]);
        fs::remove_dir_all(&dir).unwrap();
        let severity = |p: &mut Project, partial: bool, lto: bool| {
            let mut idx = Index::default();
            (idx.partial, idx.lto) = (partial, lto);
            p.index = Some(Ok(idx));
            p.check();
            p.checks
                .iter()
                .find(|q| q.message.contains("zephyr,canbus"))
                .map(|q| q.severity)
        };
        assert_eq!(severity(&mut p, true, false), Some(Severity::Warning));
        assert_eq!(severity(&mut p, false, true), Some(Severity::Warning));
        assert_eq!(severity(&mut p, false, false), Some(Severity::Note));
    }

    /// `/chosen` gives a role through an alias, with the options after its colon left out.
    #[test]
    fn roles_through_aliases() {
        let dts = "/dts-v1/;\n/ {\n\taliases { serial0 = \"/soc/serial@1\"; };\n\t\
                   chosen { stdout-path = \"serial0:115200n8\"; };\n\tsoc { serial@1 { }; };\n};\n";
        let (dir, p) = alone("roles", dts, &[]);
        fs::remove_dir_all(&dir).unwrap();
        let role = ("stdout-path".to_string(), "/soc/serial@1".to_string());
        assert_eq!(p.roles(), [role]);
    }

    /// The explorer's kernel bindings come from [`Project::binding_scan`]: none until they land,
    /// then the kinds they give. A tree read again keeps the bindings that cover its
    /// compatibles and scans for new ones.
    #[test]
    fn kernel_bindings_land_later() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        let dtb = fixtures.join("live/board.dtb");
        let mut p = Project::open(&dtb, None, &config::Zephyr::default()).unwrap();
        let kernel = |source: &Path| {
            let (dir, source, arch) = (fixtures.clone(), source.into(), "arm".into());
            Context::Kernel(Kernel { dir, source, arch })
        };
        let source = fixtures.join("linux_binding");
        p.merged = source::parse("/ {\n\tserial@1000 { compatible = \"st,stm32h7-uart\"; };\n};\n");
        (p.tree, p.context) = (Tree::Annotated, kernel(&source));
        let scan = p.binding_scan().unwrap();
        assert!(p.linux_bindings().is_none());
        assert_eq!(p.kinds().get("/serial@1000"), None);
        p.take(scan());
        assert!(p.linux_bindings().is_some() && p.binding_scan().is_none());
        assert_eq!(p.kinds()["/serial@1000"].word, "serial");

        // A source tree without bindings scans to none: what refer gives back tells a kept
        // scan from a new one.
        let b = || blob::read(&fs::read(&dtb).unwrap()).unwrap();
        let all: Vec<String> = b()
            .doc
            .walk()
            .flat_map(Node::compatibles)
            .map(String::from)
            .collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let none = kernel(&fixtures.join("no-such-tree"));
        let (_, kept) = refer(b(), &none, Some(linux_binding::scan(&source, &all)));
        assert_eq!(
            kept.unwrap().root,
            source.join("Documentation/devicetree/bindings")
        );
        let (_, new) = refer(b(), &none, Some(linux_binding::scan(&source, &all[1..])));
        assert_eq!(new.unwrap().root, PathBuf::new());
    }

    /// A child of `/reserved-memory` with an address is a memory region on a blob alone and on
    /// a kernel tree, one with only a size is not, and a Zephyr tree leaves both alone.
    #[test]
    fn reserved_memory_is_memory_off_zephyr() {
        let dts = "/dts-v1/;\n/ { #address-cells = <1>; #size-cells = <1>;\n\
                   reserved-memory { #address-cells = <1>; #size-cells = <1>; ranges;\n\
                   optee@dd000000 { reg = <0xdd000000 0x2000000>; no-map; };\n\
                   linux,cma { size = <0x800000>; reusable; }; }; };\n";
        let (dir, mut p) = alone("reserved-memory", dts, &[]);
        let (source, arch) = (dir.clone(), "arm".into());
        let kernel = Context::Kernel(Kernel {
            dir: dir.clone(),
            source,
            arch,
        });
        let mut seen = vec![];
        for (tree, context) in [
            (Tree::Dts, Context::Alone),
            (Tree::Blob, Context::Alone),
            (Tree::Annotated, kernel),
        ] {
            (p.tree, p.context, p.kinds) = (tree, context, OnceCell::new());
            let k = |path: &str| {
                let k = p.kinds().get(path)?;
                Some((k.word.clone(), k.region, k.fact.clone()))
            };
            seen.push((
                k("/reserved-memory/optee@dd000000"),
                k("/reserved-memory/linux,cma"),
            ));
        }
        fs::remove_dir_all(&dir).unwrap();
        let optee = Some((
            "memory".into(),
            Some((0xdd000000, 0x2000000)),
            Some("32 MiB".into()),
        ));
        assert_eq!(seen, [(None, None), (optee.clone(), None), (optee, None)]);
    }
}
