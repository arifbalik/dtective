//! The live tree of a running Linux system: its flattened devicetree, the device the kernel made
//! for each node and the driver bound to it, what waits in deferred probe, what holds each pin,
//! and the kernel config.
//!
//! One walk prints all of it as text with the blob last. Over ssh it is the POSIX sh script
//! [`SCRIPT`]; on the board itself it is [`walk`], which prints the same bytes; [`parse`] reads
//! both into a [`Snapshot`].

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::blob::{self, Blob};
use crate::pin::{self, Pin, Port};
use crate::source::{Doc, Node};

/// The live tree of the system dtective runs on, which also names it on the command line.
pub const FDT: &str = "/sys/firmware/fdt";

/// Why the walk printed no blob when it was there.
const DENIED: &str = "/sys/firmware/fdt is readable by root only";

/// The live tree is there but only root may read it; the command line exits with 1 on it.
#[derive(Debug)]
pub struct NeedsRoot(pub String);

impl std::fmt::Display for NeedsRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedsRoot {}

/// The walk sent to `sh -s` over ssh. Its first argument is the root the system is mounted at.
pub const SCRIPT: &str = include_str!("live.sh");

/// What reads the kernel log, util-linux's `dmesg` or busybox's.
const DMESG: &str = "dmesg 2>/dev/null || busybox dmesg\n";

/// Where the live tree is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// The system dtective runs on.
    Local,
    /// A host reached with the system `ssh`, as `ssh:host` names it.
    Ssh(&'a str),
}

impl<'a> Target<'a> {
    /// `ssh:host` as a target; `None` for anything else, `ssh:root@` too.
    pub fn parse(arg: &'a str) -> Option<Self> {
        let host = arg.strip_prefix("ssh:")?;
        (!host_name(host).is_empty()).then_some(Target::Ssh(host))
    }
}

/// `host` without the user: `mp135` for `root@mp135`.
fn host_name(host: &str) -> &str {
    host.rsplit_once('@').map_or(host, |(_, h)| h)
}

/// The live tree `arg` names: `ssh:HOST`, or [`FDT`] for this system, however the path to it is
/// written.
pub fn source(arg: &Path) -> Option<&str> {
    let s = arg.to_str()?;
    if s == FDT || Target::parse(s).is_some() {
        return Some(s);
    }
    (dunce::canonicalize(arg).ok()? == Path::new(FDT)).then_some(FDT)
}

/// The warnings Kbuild turns off when it builds a dtb, for a live tree no build's own flags are
/// given for. `-Wno-interrupt_map` is left out: dtc before 1.6.1 stops on it.
pub const KBUILD_FLAGS: [&str; 5] = [
    "-Wno-unique_unit_address",
    "-Wno-unit_address_vs_reg",
    "-Wno-avoid_unnecessary_addr_size",
    "-Wno-alias_paths",
    "-Wno-simple_bus_reg",
];

/// One device whose `of_node` points into the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The devicetree path of its node, such as `/soc/i2c@40012000`.
    pub node: String,
    /// The device name, such as `40012000.i2c`.
    pub name: String,
    /// The bound driver, `None` when no driver holds the device.
    pub driver: Option<String>,
}

/// A device waiting in deferred probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deferred {
    pub name: String,
    /// The reason the kernel gives; kernels before 5.9 and some drivers give none.
    pub reason: Option<String>,
}

/// The live tree as read at one moment; a new read makes a new snapshot.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// When the walk started.
    pub read_at: SystemTime,
    /// The bytes of `/sys/firmware/fdt`.
    pub fdt: Vec<u8>,
    /// Every device with an `of_node`, sorted by node.
    pub devices: Vec<Device>,
    /// The deferred probe list; `None` when debugfs could not be read.
    pub deferred: Option<Vec<Deferred>>,
    /// `/proc/config.gz` as text; `None` when the kernel does not provide it.
    pub config: Option<String>,
    /// What debugfs says holds each pin; empty when it could not be read.
    pub pins: Pins,
    /// The running kernel's module files.
    pub modules: Modules,
}

/// The running kernel's module files in `/lib/modules/<release>` and the loaded modules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Modules {
    /// The kernel release; empty when the walk did not say.
    pub release: String,
    /// Each `of:` alias of modules.alias and modules.builtin.modinfo with its module; `None`
    /// when modules.alias could not be read.
    pub aliases: Option<Vec<(String, String)>>,
    /// The built-in modules, each with its source file when modinfo gives it.
    pub builtin: HashMap<String, Option<String>>,
    pub loaded: Vec<String>,
}

/// A module that would drive a node, as the system's module files say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Module {
    pub state: ModState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The source file of a built-in module.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The line in words: `module stm32_dcmipp, not loaded`.
    #[serde(skip)]
    pub words: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModState {
    Loaded,
    NotLoaded,
    BuiltIn,
    /// No module on the system matches the node's compatibles.
    NoMatch,
}

/// Whether `text` matches the glob `pat` of `*` and `?`, as modprobe matches an alias.
fn glob(pat: &[u8], text: &[u8]) -> bool {
    match pat.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        Some((&c, rest)) => text
            .split_first()
            .is_some_and(|(&t, more)| (c == b'?' || c == t) && glob(rest, more)),
    }
}

/// The pins of every pin controller and the requested GPIO lines, as debugfs gives them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins {
    pub mux: Vec<Muxed>,
    pub gpio: Vec<Requested>,
    /// The GPIO chips that print their lines in a format of their own.
    pub unread: Vec<Chip>,
}

/// One pin of a pin controller's `pinmux-pins`, as pinmux.c prints it:
/// `pin 9 (PA9): device 4c000000.serial function af7 group PA9`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Muxed {
    /// The controller's debugfs directory: its device name, then `-` and the pin controller's
    /// own name when that differs.
    #[serde(skip)]
    pub ctl: String,
    #[serde(skip)]
    pub number: u64,
    /// The pin's name as the kernel gives it.
    #[serde(skip)]
    pub name: String,
    /// The line as the kernel wrote it.
    pub line: String,
    /// The device whose pinctrl state muxed the pin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The GPIO range and number that requested it as a GPIO: `GPIOA:525`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
}

/// A GPIO line a consumer requested, from debugfs `gpio`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Requested {
    /// The GPIO chip's device, `gpiochip0`, and the device it belongs to, `0-0021`.
    #[serde(skip)]
    pub chip: String,
    #[serde(skip)]
    pub parent: Option<String>,
    /// The line's offset in its chip.
    #[serde(skip)]
    pub offset: u64,
    /// The line as the kernel wrote it.
    pub line: String,
    pub consumer: String,
    /// Direction and value, then IRQ and ACTIVE LOW when they hold: `out hi ACTIVE LOW`.
    pub state: String,
}

/// What the kernel made of one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State<'a> {
    /// A device of the node is bound to these drivers.
    Bound(Vec<&'a str>),
    /// The node has a device, no driver holds it and it is not waiting.
    NoDriver,
    /// The kernel created no device for the node.
    NoDevice,
    /// A device of the node waits in deferred probe, with the kernel's reason when it gives one.
    Deferred(Option<&'a str>),
    /// The node has a device that no driver holds, and debugfs could not be read to tell
    /// whether it waits in deferred probe.
    DeferredUnknown,
}

impl Snapshot {
    /// The state of the node at devicetree path `node`.
    pub fn state(&self, node: &str) -> State<'_> {
        let devices: Vec<&Device> = self.devices.iter().filter(|d| d.node == node).collect();
        if devices.is_empty() {
            return State::NoDevice;
        }
        let mut drivers: Vec<&str> = Vec::new();
        for driver in devices.iter().filter_map(|d| d.driver.as_deref()) {
            if !drivers.contains(&driver) {
                drivers.push(driver);
            }
        }
        if !drivers.is_empty() {
            return State::Bound(drivers);
        }
        let Some(deferred) = &self.deferred else {
            return State::DeferredUnknown;
        };
        let waiting = devices
            .iter()
            .find_map(|d| deferred.iter().find(|w| w.name == d.name));
        waiting.map_or(State::NoDriver, |w| State::Deferred(w.reason.as_deref()))
    }
}

/// What the kernel made of a node, as one mark: the node's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Bound,
    /// No driver holds the device, as a timer's, because code of the `--build` kernel set the
    /// node up at boot: a `*_OF_DECLARE` table, or syscon for a `syscon` node.
    SetUpAtBoot,
    NoDriver,
    Deferred,
    NoDevice,
    Unknown,
}

impl Mark {
    /// The state in words, as the line after a re-read names it.
    pub fn word(self) -> &'static str {
        match self {
            Mark::Bound => "bound",
            Mark::SetUpAtBoot => "set up at boot",
            Mark::NoDriver => "no driver",
            Mark::Deferred => "deferred",
            Mark::NoDevice => "no device",
            Mark::Unknown => "unknown",
        }
    }
}

impl State<'_> {
    pub fn mark(&self) -> Mark {
        match self {
            State::Bound(_) => Mark::Bound,
            State::NoDriver => Mark::NoDriver,
            State::NoDevice => Mark::NoDevice,
            State::Deferred(_) => Mark::Deferred,
            State::DeferredUnknown => Mark::Unknown,
        }
    }
}

/// One line of a node's `driver` section: its state, the device and the driver bound to it, and
/// the kernel's reason for a deferred probe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Seen {
    pub state: Mark,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The bound driver, or the `*_OF_DECLARE` macro or syscon that set the node up at boot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A kernel build gives the tree its drivers. Without one, a device no driver holds may
    /// still be set up by code: it only has no driver bound.
    #[serde(skip)]
    pub build: bool,
}

impl Seen {
    /// The line in words, with `who` naming a node without a device: `5a000000.dcmipp has no
    /// driver`, or without a kernel build `no driver bound to 5a000000.dcmipp`.
    pub fn words(&self, who: &str) -> String {
        let device = self.device.as_deref().unwrap_or(who);
        let (driver, none) = (
            self.driver.as_deref().unwrap_or(""),
            match self.build {
                true => format!("{device} has no driver"),
                false => format!("no driver bound to {device}"),
            },
        );
        match self.state {
            Mark::Bound => format!("{driver} bound to {device}"),
            Mark::SetUpAtBoot => format!("{device} set up at boot by {driver}"),
            Mark::NoDriver => none,
            Mark::Deferred => format!("{device} deferred"),
            Mark::NoDevice => format!("{who} has no device"),
            Mark::Unknown => format!("{none}; deferred or not is unknown"),
        }
    }
}

/// What debugfs says holds one pin: its line in `pinmux-pins` and its requested GPIO line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Held {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mux: Option<Muxed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpio: Option<Requested>,
    /// Why what holds the pin cannot be told from the tree's side or the kernel's.
    #[serde(skip)]
    pub unread: Option<String>,
}

impl Held {
    /// The device whose pinctrl state muxed the pin.
    pub fn device(&self) -> Option<&str> {
        self.mux.as_ref()?.device.as_deref()
    }

    /// Whether a GPIO consumer holds the pin.
    pub fn requested(&self) -> bool {
        self.gpio.is_some() || self.mux.as_ref().is_some_and(|m| m.gpio.is_some())
    }

    /// The holder in a few words: `4c000000.serial af7`, `red:status out hi` or `UNCLAIMED`.
    pub fn short(&self) -> String {
        let m = self.mux.as_ref();
        let (device, function) = (self.device(), m.and_then(|m| m.function.as_deref()));
        match (device, &self.gpio, m.and_then(|m| m.gpio.as_deref())) {
            (Some(d), ..) => [Some(d), function]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" "),
            (_, Some(g), _) => format!("{} {}", g.consumer, g.state),
            (_, _, Some(g)) => format!("GPIO {g}"),
            _ if self.unread.is_some() => "not known".into(),
            _ => "UNCLAIMED".into(),
        }
    }
}

/// A live tree: where it was read, as the command line names it, its snapshot, and the labels a
/// kernel build's tree gives its nodes by path.
#[derive(Clone, Debug)]
pub struct Live {
    pub source: String,
    pub snap: Snapshot,
    pub labels: HashMap<String, Vec<String>>,
    /// The dtb `--build` named, whose kernel build gives the tree its context.
    pub build: Option<PathBuf>,
    /// The nodes the build's code sets up at boot, by path, each with what sets it up; filled
    /// once the build's drivers are read.
    pub boot: HashMap<String, String>,
    /// The kernel log, read apart from the walk since it changes from one read to the next;
    /// `None` until [`Live::read_log`] reads it.
    pub log: Option<Result<String, String>>,
}

impl Live {
    /// Reads the live tree `source` names, `ssh:HOST` or [`FDT`].
    pub fn read(source: &str) -> Result<Live> {
        let snap = read(Target::parse(source).unwrap_or(Target::Local), true)?;
        let (source, labels) = (source.to_string(), HashMap::new());
        Ok(Live {
            source,
            snap,
            labels,
            build: None,
            boot: HashMap::new(),
            log: None,
        })
    }

    /// Reads it again, the labels kept, and the kernel log when it was read. ssh may not ask for
    /// a password then: the explorer holds the terminal.
    pub fn reread(&mut self) -> Result<()> {
        self.snap = read(Target::parse(&self.source).unwrap_or(Target::Local), false)?;
        if self.log.is_some() {
            self.read_log(false);
        }
        Ok(())
    }

    /// Reads the kernel log with [`DMESG`], over ssh as the walk; ssh may ask for a password or
    /// a host key when `prompt`.
    pub fn read_log(&mut self, prompt: bool) {
        let out = match Target::parse(&self.source) {
            Some(Target::Ssh(host)) => ssh("ssh", host, prompt, DMESG),
            _ => Command::new("sh")
                .args(["-c", DMESG])
                .output()
                .map_err(Into::into)
                .and_then(|o| match o.status.success() {
                    true => Ok(o.stdout),
                    false => Err(anyhow!("{}", String::from_utf8_lossy(&o.stderr).trim())),
                }),
        };
        let out = out.map(|o| String::from_utf8_lossy(&o).into_owned());
        self.log = Some(out.map_err(|e| format!("{e:#}")));
    }

    /// The snapshot's blob, with the labels its nodes have no label of their own for.
    pub fn blob(&self) -> Result<Blob> {
        let mut b = blob::read(&self.snap.fdt).with_context(|| self.source.clone())?;
        fn label(nodes: &mut [Node], labels: &HashMap<String, Vec<String>>) {
            for n in nodes {
                if let (true, Some(l)) = (n.labels.is_empty(), labels.get(&n.path)) {
                    n.labels = l.clone();
                }
                label(&mut n.children, labels);
            }
        }
        label(&mut b.doc.nodes, &self.labels);
        b.doc.lookup = Default::default();
        Ok(b)
    }

    /// The host the tree was read from, without the user: `mp135` for `ssh:root@mp135`; `None`
    /// for this system.
    pub fn host(&self) -> Option<&str> {
        self.source.strip_prefix("ssh:").map(host_name)
    }

    /// When the snapshot was read, as the clock here shows it: `14:02:11`.
    pub fn time(&self) -> String {
        clock(self.snap.read_at)
    }

    /// The node's state when the tree marks it: an okay node with a compatible, but the root.
    pub fn mark(&self, n: &Node) -> Option<Mark> {
        let shown = n.path != "/" && n.okay() && n.compatibles().next().is_some();
        shown.then(|| match self.snap.state(&n.path).mark() {
            Mark::NoDriver | Mark::Unknown if self.boot.contains_key(&n.path) => Mark::SetUpAtBoot,
            m => m,
        })
    }

    /// The `driver` lines of node `n`: one per driver bound to a device of it, else one for the
    /// device that waits or has no driver, else `no device`. None when [`Live::mark`] gives none.
    pub fn seen(&self, n: &Node) -> Vec<Seen> {
        let Some(state) = self.mark(n) else {
            return Vec::new();
        };
        let snap = &self.snap;
        let devices: Vec<&Device> = snap.devices.iter().filter(|d| d.node == n.path).collect();
        let line = |device: Option<&Device>, driver: Option<String>, reason: Option<String>| Seen {
            state,
            device: device.map(|d| d.name.clone()),
            driver,
            reason,
            build: self.build.is_some(),
        };
        match state {
            Mark::Bound => {
                let mut out: Vec<Seen> = Vec::new();
                for d in devices.iter().filter(|d| d.driver.is_some()) {
                    if !out.iter().any(|s| s.driver == d.driver) {
                        out.push(line(Some(d), d.driver.clone(), None));
                    }
                }
                out
            }
            Mark::Deferred => {
                let list = snap.deferred.as_deref().unwrap_or(&[]);
                let (d, w) = (devices.iter())
                    .find_map(|&d| Some((d, list.iter().find(|w| w.name == d.name)?)))
                    .unzip();
                vec![line(d, None, w.and_then(|w| w.reason.clone()))]
            }
            Mark::SetUpAtBoot => vec![line(
                devices.first().copied(),
                self.boot.get(&n.path).cloned(),
                None,
            )],
            _ => vec![line(devices.first().copied(), None, None)],
        }
    }

    /// The modules that would drive node `n`, as the system's module files say, without a kernel
    /// build beside the tree: those whose `of:` alias matches the first compatible any matches,
    /// the way modprobe matches the kernel's modalias for the node; for a device without a driver
    /// and no match, one line that says so when modinfo gives built-in code `of:` aliases.
    pub fn modules(&self, n: &Node) -> Vec<Module> {
        let (Some(state), None, m) = (self.mark(n), &self.build, &self.snap.modules) else {
            return Vec::new();
        };
        let Some(aliases) = &m.aliases else {
            return Vec::new();
        };
        // `of:N<name>T<type>C<compatible>`, spaces made `_`, as of_modalias() writes it with one
        // compatible; the `C` after it is for the aliases that end in `C*`.
        let name = n.name.split('@').next().unwrap_or_default();
        let kind = n.prop("device_type").and_then(|p| p.strs().next());
        let head = format!("of:N{name}T{}", kind.unwrap_or("(null)"));
        let mut out: Vec<Module> = Vec::new();
        for c in n.compatibles() {
            let alias = format!("{head}C{}", c.replace(' ', "_"));
            let more = format!("{alias}C");
            let hits = aliases.iter().filter(|(a, _)| {
                glob(a.as_bytes(), alias.as_bytes()) || glob(a.as_bytes(), more.as_bytes())
            });
            for (_, name) in hits {
                if out.iter().any(|o| o.name.as_ref() == Some(name)) {
                    continue;
                }
                let (state, file) = match m.builtin.get(name) {
                    Some(file) => (ModState::BuiltIn, file.clone()),
                    None if m.loaded.contains(name) => (ModState::Loaded, None),
                    None => (ModState::NotLoaded, None),
                };
                let words = match (state, &file) {
                    (ModState::BuiltIn, f) => format!("built in, {}", f.as_ref().unwrap_or(name)),
                    (ModState::Loaded, _) => format!("module {name}, loaded"),
                    _ => format!("module {name}, not loaded"),
                };
                let name = Some(name.clone());
                out.push(Module {
                    state,
                    name,
                    file,
                    words,
                });
            }
            if !out.is_empty() {
                return out;
            }
        }
        // Kernels whose modinfo gives built-in code no `of:` alias could drive the node unseen.
        let builtin_aliases = aliases.iter().any(|(_, name)| m.builtin.contains_key(name));
        if builtin_aliases && matches!(state, Mark::NoDriver | Mark::Unknown) {
            let on = self.host().unwrap_or("this system");
            let words = format!(
                "no module on {on} matches {}",
                n.compatibles().collect::<Vec<_>>().join(" or ")
            );
            out.push(Module {
                state: ModState::NoMatch,
                name: None,
                file: None,
                words,
            });
        }
        out
    }

    /// The status line's own line on a live tree whose module files cannot be read, without a
    /// kernel build beside it.
    pub fn modules_note(&self) -> Option<String> {
        let m = &self.snap.modules;
        if self.build.is_some() || m.aliases.is_some() || m.release.is_empty() {
            return None;
        }
        let on = self.host().map(|h| format!(" on {h}")).unwrap_or_default();
        Some(format!(
            "/lib/modules/{} cannot be read{on}: drivers are named only when bound",
            m.release
        ))
    }

    /// The nodes whose state the snapshot `was` gave otherwise, by name, each with the state
    /// before and now.
    pub fn moved(&self, was: &Snapshot, doc: &Doc) -> Vec<(String, Mark, Mark)> {
        let before = Live {
            snap: was.clone(),
            ..self.clone()
        };
        let pair = |n: &Node| Some((n.name.clone(), before.mark(n)?, self.mark(n)?));
        doc.walk()
            .filter_map(pair)
            .filter(|(_, a, b)| a != b)
            .collect()
    }

    /// The node of the device named `name`.
    pub fn node_of(&self, name: &str) -> Option<&str> {
        let d = self.snap.devices.iter().find(|d| d.name == name)?;
        Some(&d.node)
    }

    /// What debugfs says holds each pin of `doc`, by the pin as the kernel tree's pin map names
    /// it: the pins of every pin controller, by the kernel's name of the pin when a GPIO line has
    /// that name too and else by the kernel's name alone, and each requested GPIO line by its
    /// controller's node and line. The pins of a controller in `undecoded`, whose claims the tree
    /// does not give, and the lines of a chip that prints its own format, are unread. `None`
    /// when debugfs could not be read.
    pub fn held(&self, doc: &Doc, undecoded: &[&Node]) -> Option<Vec<(Pin, Held)>> {
        self.snap.deferred.as_ref()?;
        let map = pin::Map::new(doc, true);
        let node = |dev: &str| doc.find_path(self.node_of(dev)?);
        let mut named: HashMap<String, Pin> = HashMap::new();
        for n in doc.walk().filter(|n| n.prop("gpio-controller").is_some()) {
            let lines = crate::binding::num(n, "ngpios").unwrap_or(32);
            for p in (0..lines).filter_map(|i| map.gpio(n, i)) {
                named.entry(p.to_string()).or_insert(p);
            }
        }
        let mut out: Vec<(Pin, Held)> = Vec::new();
        fn at(out: &mut Vec<(Pin, Held)>, pin: Pin) -> &mut Held {
            let i = out.iter().position(|(p, _)| *p == pin).unwrap_or_else(|| {
                out.push((pin, Held::default()));
                out.len() - 1
            });
            &mut out[i].1
        }
        for m in &self.snap.pins.mux {
            // The controller's directory is its device's name, maybe with `-` and more after it.
            let ctl = (self.snap.devices.iter())
                .filter(|d| {
                    m.ctl
                        .strip_prefix(&d.name)
                        .is_some_and(|r| r.is_empty() || r.starts_with('-'))
                })
                .max_by_key(|d| d.name.len());
            let n = ctl.and_then(|c| doc.find_path(&c.node));
            let read = n.filter(|n| !undecoded.iter().any(|u| ptr::eq(*u, *n)));
            // A pin of a controller the tree reads by the kernel's names, as the tree names it.
            let group = m.line.rsplit_once(" group ").map(|(_, g)| g);
            let kernel = read.and_then(|n| {
                let key = match pin::by_group(n)? {
                    true => group.unwrap_or(&m.name),
                    false => &m.name,
                };
                let port = Port::Name(n.row, pin::Natural(key.into()));
                Some(Pin { port, pin: 0 })
            });
            let name = Pin {
                port: Port::Pad(m.name.clone()),
                pin: m.number,
            };
            let pin = kernel.unwrap_or_else(|| named.get(&m.name).cloned().unwrap_or(name));
            let h = at(&mut out, pin);
            h.mux = Some(m.clone());
            match n {
                _ if read.is_some() => {}
                n => {
                    let who = n.map_or(&*m.ctl, crate::check::who);
                    h.unread = Some(format!(
                        "{who} not decoded yet: the tree's claims are not known"
                    ));
                }
            }
        }
        for g in &self.snap.pins.gpio {
            let ctl = node(&g.chip).or_else(|| node(g.parent.as_deref()?));
            if let Some(pin) = ctl.and_then(|n| map.gpio(n, g.offset)) {
                at(&mut out, pin).gpio = Some(g.clone());
            }
        }
        for c in &self.snap.pins.unread {
            let Some(n) = node(&c.name).or_else(|| node(c.parent.as_deref()?)) else {
                continue;
            };
            let why = format!(
                "{} lists its lines its own way: what holds them is not known",
                c.name
            );
            for p in (0..c.lines).filter_map(|i| map.gpio(n, i)) {
                at(&mut out, p).unread.get_or_insert_with(|| why.clone());
            }
        }
        Some(out)
    }

    /// The Kconfig block's line on a tree without a kernel build to read the symbols from.
    pub fn kconfig_note(&self) -> String {
        let values = self
            .snap
            .config
            .as_ref()
            .map(|_| "; values from /proc/config.gz");
        format!(
            "which symbol builds this node needs --build <dtb>{}",
            values.unwrap_or_default()
        )
    }
}

/// A blob written to a file of its own in the temporary folder, for dtc to read; removed when
/// dropped.
pub struct TempBlob(pub std::path::PathBuf);

impl TempBlob {
    pub fn new(fdt: &[u8]) -> Option<TempBlob> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!("{}-{}-{n}.dtb", crate::NAME, std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::write(&path, fdt).ok().map(|_| TempBlob(path))
    }
}

impl Drop for TempBlob {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// `t` on the clock here, `14:02:11`, at the offset from UTC `date +%z` gives, else at UTC.
pub fn clock(t: SystemTime) -> String {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    let offset = *OFFSET.get_or_init(|| {
        let out = Command::new("date").arg("+%z").output().ok();
        let z = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        let z = z.unwrap_or_default();
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let n: i64 = z.get(1..5).and_then(|n| n.parse().ok()).unwrap_or(0);
        sign * (n / 100 * 3600 + n % 100 * 60)
    });
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let s = (secs + offset).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Reads the live tree of `target` and stamps it with the time the read started; ssh may ask
/// for a password or a host key when `prompt`.
pub fn read(target: Target, prompt: bool) -> Result<Snapshot> {
    let at = SystemTime::now();
    let out = match target {
        Target::Local => walk(Path::new("/")),
        Target::Ssh(host) => ssh("ssh", host, prompt, SCRIPT)?,
    };
    parse(&out, at).map_err(|e| match target {
        _ if e.to_string() != DENIED => match target {
            Target::Ssh(host) => anyhow!("ssh:{host}: {e}"),
            Target::Local => e,
        },
        Target::Ssh(host) => {
            let name = host_name(host);
            NeedsRoot(format!("ssh:{host}: {DENIED}; use ssh:root@{name}")).into()
        }
        Target::Local => NeedsRoot(DENIED.into()).into(),
    })
}

/// Runs `script`, such as [`SCRIPT`], on `host` with `program` (the system `ssh`), the host after
/// `--` so it is never read as an option, and returns what it printed. Without `prompt`, ssh
/// fails where it would ask on the terminal.
fn ssh(program: &str, host: &str, prompt: bool, script: &str) -> Result<Vec<u8>> {
    let batch = ["-o", "BatchMode=yes"].into_iter().filter(|_| !prompt);
    let mut child = Command::new(program)
        .args(batch.chain(["--", host, "sh", "-s"]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    // A connection that fails closes the pipe early; its error is on stderr.
    let _ = child.stdin.take().unwrap().write_all(script.as_bytes());
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("no message");
        bail!("ssh {host}: {}", line.trim());
    }
    Ok(out.stdout)
}

/// The walk of [`SCRIPT`] in Rust, over the system mounted at `root`: the same bytes.
pub fn walk(root: &Path) -> Vec<u8> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let link = |p: &Path| {
        fs::read_link(p)
            .ok()
            .map(|t| t.to_string_lossy().into_owned())
    };
    let node_of = |of_node: &Path| {
        let target = link(of_node)?;
        let node = (target.split_once("/firmware/devicetree/base")).map_or(&*target, |(_, p)| p);
        Some(if node.is_empty() { "/" } else { node }.to_string())
    };
    let mut devices: Vec<String> = walkdir::WalkDir::new(root.join("sys/devices"))
        .into_iter()
        .flatten()
        .filter(|e| e.file_name() == "of_node")
        .filter_map(|e| {
            let dir = e.path().parent()?;
            let node = node_of(e.path())?;
            // A device under one of the same node, such as a UART's serial core port, is that one's.
            if dir
                .parent()
                .and_then(|up| node_of(&up.join("of_node")))
                .as_ref()
                == Some(&node)
            {
                return None;
            }
            // Neither is a class device, such as an MDIO bus or a regulator, nor a cpu: no
            // driver binds them.
            if let Some(s) = link(&dir.join("subsystem"))
                && (!dir.join("subsystem/drivers").is_dir() || s.ends_with("/bus/cpu"))
            {
                return None;
            }
            let driver = link(&dir.join("driver")).and_then(|t| name(Path::new(&t)));
            Some(format!(
                "{node}\t{}\t{}\n",
                name(dir)?,
                driver.unwrap_or_default()
            ))
        })
        .collect();
    devices.sort();
    let mut out = format!("@devices\n{}", devices.concat()).into_bytes();
    let mut section = |head: &str, text: Option<Vec<u8>>, otherwise: &str| match text {
        // As sh's $(...) leaves it: trailing newlines dropped, one added back.
        Some(t) => {
            let end = t.iter().rposition(|&b| b != b'\n').map_or(0, |i| i + 1);
            out.extend_from_slice(format!("{head}\n").as_bytes());
            out.extend_from_slice(&t[..end]);
            out.push(b'\n');
        }
        None => out.extend_from_slice(format!("{otherwise}\n").as_bytes()),
    };
    let deferred = fs::read(root.join("sys/kernel/debug/devices_deferred")).ok();
    section("@deferred", deferred, "@deferred unreadable");
    let dirs = fs::read_dir(root.join("sys/kernel/debug/pinctrl")).into_iter();
    let mut muxes: Vec<PathBuf> = (dirs.flatten().flatten())
        .map(|e| e.path().join("pinmux-pins"))
        .filter(|f| f.exists())
        .collect();
    // As `LC_ALL=C sort` orders the paths.
    muxes.sort_by(|a, b| {
        a.as_os_str()
            .as_encoded_bytes()
            .cmp(b.as_os_str().as_encoded_bytes())
    });
    for f in muxes {
        let dir = f.parent().and_then(name).unwrap_or_default();
        section(
            &format!("@pinmux {dir}"),
            Some(fs::read(&f).unwrap_or_default()),
            "",
        );
    }
    let gpio = fs::read(root.join("sys/kernel/debug/gpio")).ok();
    if gpio.is_some() {
        section("@gpio", gpio, "");
    }
    section(
        "@config",
        gunzip(&root.join("proc/config.gz")),
        "@config absent",
    );
    let v = fs::read_to_string(root.join("proc/sys/kernel/osrelease")).unwrap_or_default();
    let v = v.trim_end_matches('\n');
    let d = root.join("lib/modules").join(v);
    match fs::read(d.join("modules.alias")) {
        Ok(alias) => {
            let read = |f: PathBuf| fs::read(f).unwrap_or_default();
            out.extend(format!("@modules {v}\n").bytes().chain(alias));
            out.extend(
                b"\n@builtin\n"
                    .iter()
                    .chain(&read(d.join("modules.builtin.modinfo"))),
            );
            out.extend(b"\n@loaded\n");
            let loaded = String::from_utf8_lossy(&read(root.join("proc/modules"))).into_owned();
            for l in loaded.lines() {
                out.extend(l.split_whitespace().next().unwrap_or_default().bytes());
                out.push(b'\n');
            }
        }
        Err(_) => out.extend(format!("@modules {v} unreadable\n").bytes()),
    }
    match fs::read(root.join("sys/firmware/fdt")) {
        Ok(fdt) => out.extend([b"@fdt\n".as_slice(), &fdt].concat()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => out.extend(b"@fdt absent\n"),
        Err(_) => out.extend(b"@fdt denied\n"),
    }
    out
}

/// `file` decompressed by the system's `gzip -dc`, else `zcat`, as the script does it.
fn gunzip(file: &Path) -> Option<Vec<u8>> {
    [("gzip", &["-dc"][..]), ("zcat", &[])]
        .into_iter()
        .find_map(|(program, args)| {
            let input = fs::File::open(file).ok()?;
            let out = Command::new(program)
                .args(args)
                .stdin(input)
                .stderr(Stdio::null())
                .output();
            out.ok().filter(|o| o.status.success()).map(|o| o.stdout)
        })
}

/// Reads what [`SCRIPT`] or [`walk`] printed, read at `read_at`. Lines before the walk's start,
/// such as a login script's greeting, are skipped.
pub fn parse(out: &[u8], read_at: SystemTime) -> Result<Snapshot> {
    let find = |hay: &[u8], pat: &[u8]| hay.windows(pat.len()).position(|w| w == pat);
    let start = find(out, b"@devices\n").context("the target did not run dtective's walk")?;
    let out = &out[start..];
    let (text, fdt) = match find(out, b"\n@fdt\n") {
        Some(i) => (&out[..=i], Some(&out[i + 6..])),
        None => (out, None),
    };
    let mut snap = Snapshot {
        read_at,
        fdt: Vec::new(),
        devices: Vec::new(),
        deferred: None,
        config: None,
        pins: Pins::default(),
        modules: Modules::default(),
    };
    let (mut section, mut chip) = ("", Chip::default());
    for line in String::from_utf8_lossy(text).lines() {
        if let Some(head) = line.strip_prefix('@') {
            match head {
                "deferred" => snap.deferred = Some(Vec::new()),
                "config" => snap.config = Some(String::new()),
                h if h.starts_with("modules ") => {
                    let v = &h["modules ".len()..];
                    let (v, read) = v
                        .strip_suffix(" unreadable")
                        .map_or((v, true), |v| (v, false));
                    snap.modules.release = v.into();
                    snap.modules.aliases = read.then(Vec::new);
                }
                "fdt denied" => bail!(DENIED),
                "fdt absent" => bail!(
                    "the target has no /sys/firmware/fdt: its kernel did not boot from a devicetree"
                ),
                _ => {}
            }
            section = head;
            continue;
        }
        if let Some(ctl) = section.strip_prefix("pinmux ") {
            snap.pins.mux.extend(muxed(ctl, line));
            continue;
        }
        if section == "gpio" {
            // A chip's header, a line in gpiolib's format, or one in the chip's own.
            if line.starts_with("gpiochip") {
                chip = Chip::new(line);
            } else if let Some(r) = requested(&chip, line) {
                snap.pins.gpio.push(r);
            } else if !line.is_empty() && !free(line) && !snap.pins.unread.contains(&chip) {
                snap.pins.unread.push(chip.clone());
            }
            continue;
        }
        let m = &mut snap.modules;
        match (section, &mut m.aliases) {
            // `alias of:N*T*Cst,stm32-uart stm32_usart`
            (s, Some(list)) if s.starts_with("modules ") => {
                let alias = line
                    .strip_prefix("alias of:")
                    .and_then(|l| l.rsplit_once(' '));
                list.extend(alias.map(|(a, m)| (format!("of:{a}"), m.to_string())));
            }
            // NUL-separated `stm32_usart.alias=of:N*T*Cst,stm32-uart`, `stm32_usart.file=...`
            ("builtin", Some(list)) => {
                for entry in line.split('\0') {
                    let Some((name, (key, value))) = entry
                        .split_once('.')
                        .and_then(|(n, kv)| Some((n.to_string(), kv.split_once('=')?)))
                    else {
                        continue;
                    };
                    let file = m.builtin.entry(name.clone()).or_default();
                    match key {
                        "file" => *file = Some(value.into()),
                        "alias" if value.starts_with("of:") => list.push((value.into(), name)),
                        _ => {}
                    }
                }
            }
            ("loaded", _) => m.loaded.extend(
                line.split(' ')
                    .next()
                    .filter(|n| !n.is_empty())
                    .map(String::from),
            ),
            _ => {}
        }
        let mut fields = line.splitn(3, '\t').map(str::to_owned);
        let given = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        match (section, &mut snap.deferred, &mut snap.config) {
            ("devices", ..) => snap.devices.push(Device {
                node: fields.next().unwrap_or_default(),
                name: fields.next().unwrap_or_default(),
                driver: given(fields.next()),
            }),
            ("deferred", Some(list), _) if !line.is_empty() => list.push(Deferred {
                name: fields.next().unwrap_or_default(),
                reason: given(fields.next()).map(|r| r.trim().to_owned()),
            }),
            ("config", _, Some(config)) => {
                config.push_str(line);
                config.push('\n');
            }
            _ => {}
        }
    }
    snap.fdt = fdt
        .filter(|f| !f.is_empty())
        .context("the walk printed no devicetree")?
        .to_vec();
    Ok(snap)
}

/// A line of `pinmux-pins`, strict (`device D`, `GPIO G`, `UNCLAIMED`) or not (`D G`, each
/// `(MUX UNCLAIMED)` or `(GPIO UNCLAIMED)` when free), a hog marked ` (HOG)`, then the function and
/// group when a mux setting holds; `None` for the lines above the pins.
fn muxed(ctl: &str, line: &str) -> Option<Muxed> {
    let rest = line.strip_prefix("pin ")?;
    let (number, rest) = rest.split_once(" (")?;
    let (name, rest) = rest.split_once("): ")?;
    let (owners, function) = match rest.split_once(" function ") {
        Some((o, f)) => (o, f.split_once(" group ").map_or(f, |(f, _)| f).into()),
        None => (rest, None),
    };
    let owners = owners.strip_suffix(" (HOG)").unwrap_or(owners);
    let some = |s: &str| Some(s.to_string());
    let (device, gpio) = if let Some(d) = owners.strip_prefix("device ") {
        (some(d), None)
    } else if let Some(g) = owners.strip_prefix("GPIO ") {
        (None, some(g))
    } else if owners == "UNCLAIMED" {
        (None, None)
    } else {
        let (mux, gpio) = match owners.strip_prefix("(MUX UNCLAIMED)") {
            Some(g) => (None, g.trim_start()),
            None => owners
                .split_once(' ')
                .map_or((some(owners), ""), |(m, g)| (some(m), g)),
        };
        (
            mux,
            some(gpio).filter(|g| !g.is_empty() && g != "(GPIO UNCLAIMED)"),
        )
    };
    Some(Muxed {
        ctl: ctl.into(),
        number: number.parse().ok()?,
        name: name.into(),
        line: line.into(),
        device,
        gpio,
        function: function.map(String::from),
    })
}

/// The header of one GPIO chip in debugfs `gpio`: `gpiochip0: 16 GPIOs, parent:
/// platform/soc:pinctrl@50002000, GPIOA:`, before 6.5 `gpiochip0: GPIOs 0-15, ...`, whose lines
/// count from the first number rather than 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chip {
    pub name: String,
    pub parent: Option<String>,
    base: u64,
    pub lines: u64,
}

impl Chip {
    fn new(line: &str) -> Chip {
        let line = line.strip_suffix(':').unwrap_or(line);
        let (name, rest) = line.split_once(": ").unwrap_or((line, ""));
        let num = |s: &str| s.parse::<u64>().ok();
        let span = rest.strip_prefix("GPIOs ").and_then(|r| r.split_once('-'));
        let span = span.and_then(|(b, e)| Some((num(b)?, num(e.split(',').next()?)?)));
        let lines = rest.split_once(" GPIOs").and_then(|(n, _)| num(n));
        let parent = rest.split_once(", parent: ").map(|(_, p)| p);
        let parent = parent.map(|p| p.split(", ").next().unwrap_or(p));
        Chip {
            name: name.into(),
            parent: parent.map(|p| p.rsplit_once('/').map_or(p, |(_, d)| d).into()),
            base: span.map_or(0, |s| s.0),
            lines: lines.or(span.map(|(b, e)| e + 1 - b)).unwrap_or(0),
        }
    }
}

/// A requested line of `chip`, as gpiolib prints it: ` gpio-13  (PA13 |red:status) out hi ACTIVE
/// LOW`; `None` for a line no consumer holds, which has no `|`, or a chip's own format.
fn requested(chip: &Chip, line: &str) -> Option<Requested> {
    let rest = line.trim_start().strip_prefix("gpio-")?;
    let (n, rest) = rest.split_once(' ')?;
    let (inside, state) = rest.trim_start().strip_prefix('(')?.rsplit_once(')')?;
    let (_, consumer) = inside.split_once('|')?;
    Some(Requested {
        chip: chip.name.clone(),
        parent: chip.parent.clone(),
        offset: n.parse::<u64>().ok()?.checked_sub(chip.base)?,
        line: line.trim().into(),
        consumer: consumer.trim().into(),
        state: state.split_whitespace().collect::<Vec<_>>().join(" "),
    })
}

/// Whether `line` is gpiolib's line for a named line no consumer holds: ` gpio-0   (PA0   )`.
fn free(line: &str) -> bool {
    let rest = line.trim_start().strip_prefix("gpio-").unwrap_or("");
    rest.split_once(" (")
        .and_then(|(_, r)| r.strip_suffix(')'))
        .is_some_and(|r| !r.contains([')', '|']))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::project::{Project, Tree};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    const FDT: &[u8] = b"\xd0\x0d\xfe\xed\n@fdt\n\x00\xff";

    /// A fake system root: sysfs with devices, drivers and nodes, debugfs, /proc/config.gz and
    /// the blob.
    fn fake(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "{}-live-{name}-{}",
            crate::NAME,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let base = "firmware/devicetree/base";
        // (device directory under sys/devices, node, driver)
        let devices = [
            ("platform/root", "", ""),
            (
                "platform/soc/40012000.i2c",
                "/soc/i2c@40012000",
                "stm32f7-i2c",
            ),
            // A device under one of the same node is left out: the adapter of the i2c controller.
            ("platform/soc/40012000.i2c/i2c-0", "/soc/i2c@40012000", ""),
            ("platform/soc/44000000.spi", "/soc/spi@44000000", ""),
            ("platform/soc/50000000.usb", "/soc/usb@50000000", ""),
            ("platform/soc/my bus/a dev", "/soc/my node", "my drv"),
            // The second device on the node waits, the first does not.
            ("platform/soc/0.spi-cs", "/soc/spi@44000000", ""),
            // The serial core's devices under a UART are left out too. A capital sorts first in C
            // and between the lower-case names in en_US, so a sort that follows the locale shows.
            ("platform/soc/1000.serial", "/soc/Serial@1000", "uart"),
            (
                "platform/soc/1000.serial/1000.serial:0",
                "/soc/Serial@1000",
                "ctrl",
            ),
            (
                "platform/soc/1000.serial/1000.serial:0/1000.serial:0.0",
                "/soc/Serial@1000",
                "port",
            ),
            (
                "platform/soc/1000.serial/1000.serial:1",
                "/soc/Serial@1000",
                "ctrl",
            ),
        ];
        for (dir, node, driver) in devices {
            let dir = root.join("sys/devices").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::create_dir_all(root.join(format!("sys/{base}{node}"))).unwrap();
            let up = "../".repeat(
                dir.strip_prefix(root.join("sys"))
                    .unwrap()
                    .components()
                    .count(),
            );
            symlink(format!("{up}{base}{node}"), dir.join("of_node")).unwrap();
            if !driver.is_empty() {
                fs::create_dir_all(root.join("sys/bus/platform/drivers").join(driver)).unwrap();
                symlink(
                    format!("{up}bus/platform/drivers/{driver}"),
                    dir.join("driver"),
                )
                .unwrap();
            }
        }
        // A class device and a cpu are left out; one on a bus stays, even with none of the
        // bus's drivers loaded.
        for (dir, node, subsystem) in [
            (
                "platform/soc/1000.serial/mdio_bus/stmmac-0",
                "/soc/Serial@1000/mdio",
                "class/mdio_bus",
            ),
            ("system/cpu/cpu0", "/cpus/cpu@0", "bus/cpu"),
            (
                "platform/soc/50000000.usb",
                "/soc/usb@50000000",
                "bus/platform",
            ),
            (
                "platform/soc/1000.serial/serial0/serial0-0",
                "/soc/Serial@1000/bt",
                "bus/serial",
            ),
        ] {
            let dir = root.join("sys/devices").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::create_dir_all(root.join(format!("sys/{base}{node}"))).unwrap();
            fs::create_dir_all(root.join("sys").join(subsystem)).unwrap();
            let up = "../".repeat(dir.strip_prefix(root.join("sys")).unwrap().iter().count());
            symlink(format!("{up}{base}{node}"), dir.join("of_node")).ok();
            symlink(format!("{up}{subsystem}"), dir.join("subsystem")).unwrap();
        }
        for bus in ["cpu", "serial"] {
            fs::create_dir_all(root.join(format!("sys/bus/{bus}/drivers"))).unwrap();
        }
        // A device without of_node and one whose of_node is not a link are left out.
        fs::create_dir_all(root.join("sys/devices/virtual/misc/nodt")).unwrap();
        fs::write(root.join("sys/devices/virtual/misc/nodt/of_node"), "").unwrap();
        fs::create_dir_all(root.join("sys/kernel/debug")).unwrap();
        fs::write(
            root.join("sys/kernel/debug/devices_deferred"),
            "44000000.spi\tspi: wait for dma\n",
        )
        .unwrap();
        // Two pin controllers whose directories `/` and `-` sort apart in C, and one without
        // pinmux; then the GPIO lines.
        let pinctrl = root.join("sys/kernel/debug/pinctrl");
        for (dir, pins) in [
            (
                "soc:pinctrl",
                "Pinmux settings per pin\npin 9 (PA9): device 1000.serial function af7 group PA9\n",
            ),
            ("soc:pinctrl-z", "pin 400 (PZ0): UNCLAIMED\n"),
            ("confonly", ""),
        ] {
            fs::create_dir_all(pinctrl.join(dir)).unwrap();
            if !pins.is_empty() {
                fs::write(pinctrl.join(dir).join("pinmux-pins"), pins).unwrap();
            }
        }
        let gpio = "gpiochip0: 16 GPIOs, parent: platform/soc:pinctrl, GPIOA:\n \
                    gpio-13  (PA13                |red:status          ) out hi ACTIVE LOW\n\n";
        fs::write(root.join("sys/kernel/debug/gpio"), gpio).unwrap();
        fs::write(root.join("sys/firmware/fdt"), FDT).unwrap();
        fs::create_dir_all(root.join("proc")).unwrap();
        let gz = Command::new("sh")
            .args([
                "-c",
                "printf 'CONFIG_I2C_STM32F7=y\\n\\n# CONFIG_FOO is not set\\n' | gzip -c",
            ])
            .output()
            .unwrap();
        fs::write(root.join("proc/config.gz"), gz.stdout).unwrap();
        // The module files of release 6.1.0-acme: an alias file with other buses' lines, the
        // built-in modules' modinfo, NUL-separated with no newline at its end, and one loaded.
        fs::create_dir_all(root.join("proc/sys/kernel")).unwrap();
        fs::write(root.join("proc/sys/kernel/osrelease"), "6.1.0-acme\n").unwrap();
        fs::write(
            root.join("proc/modules"),
            "acme_spi 16384 0 - Live 0xbf000000\n",
        )
        .unwrap();
        let lib = root.join("lib/modules/6.1.0-acme");
        fs::create_dir_all(&lib).unwrap();
        let alias = "# Aliases extracted from modules themselves.\nalias of:N*T*Cacme,spi acme_spi\n\
                     alias of:N*T*Cacme,spiC* acme_spi\nalias platform:acme-spi acme_spi\n";
        fs::write(lib.join("modules.alias"), alias).unwrap();
        let builtin = "uart.file=drivers/tty/serial/uart\0uart.license=GPL\0\
                       uart.alias=of:N*T*Cacme,uart\0uart.alias=platform:uart";
        fs::write(lib.join("modules.builtin.modinfo"), builtin).unwrap();
        root
    }

    /// What `shell` (such as `["busybox", "sh"]`) prints running the script over `root`, in a
    /// locale that does not sort bytewise.
    fn run_sh(shell: &[&str], root: &Path) -> Vec<u8> {
        let mut child = Command::new(shell[0])
            .env("LC_ALL", "en_US.UTF-8")
            .args(&shell[1..])
            .arg("-s")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(SCRIPT.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap().stdout
    }

    fn shells() -> Vec<&'static [&'static str]> {
        let mut shells: Vec<&[&str]> = vec![&["sh"]];
        if Command::new("busybox")
            .arg("true")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            shells.push(&["busybox", "sh"]);
        }
        shells
    }

    /// The sh script and the Rust walk print the same bytes, and the parser reads the four states.
    #[test]
    fn script_and_walk_agree() {
        let root = fake("agree");
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        let snap = parse(&out, at).unwrap();
        assert_eq!(snap.read_at, at);
        assert_eq!(snap.fdt, FDT);
        assert_eq!(snap.devices.len(), 8, "{:?}", snap.devices);
        assert_eq!(
            snap.config.as_deref(),
            Some("CONFIG_I2C_STM32F7=y\n\n# CONFIG_FOO is not set\n")
        );
        assert_eq!(snap.state("/"), State::NoDriver);
        assert_eq!(
            snap.state("/soc/i2c@40012000"),
            State::Bound(vec!["stm32f7-i2c"])
        );
        assert_eq!(snap.state("/soc/my node"), State::Bound(vec!["my drv"]));
        assert_eq!(snap.state("/soc/Serial@1000"), State::Bound(vec!["uart"]));
        assert_eq!(
            snap.state("/soc/spi@44000000"),
            State::Deferred(Some("spi: wait for dma"))
        );
        assert_eq!(snap.state("/soc/usb@50000000"), State::NoDriver);
        assert_eq!(snap.state("/soc/timer"), State::NoDevice);
        assert_eq!(snap.state("/cpus/cpu@0"), State::NoDevice);
        assert_eq!(snap.state("/soc/Serial@1000/mdio"), State::NoDevice);
        assert_eq!(snap.state("/soc/Serial@1000/bt"), State::NoDriver);
        let ctls: Vec<&str> = snap.pins.mux.iter().map(|m| m.ctl.as_str()).collect();
        assert_eq!(ctls, ["soc:pinctrl-z", "soc:pinctrl"]);
        assert_eq!(snap.pins.gpio[0].consumer, "red:status");
        let m = &snap.modules;
        assert_eq!(m.release, "6.1.0-acme");
        let aliases: Vec<(&str, &str)> = (m.aliases.iter().flatten())
            .map(|(a, m)| (a.as_str(), m.as_str()))
            .collect();
        assert_eq!(
            aliases,
            [
                ("of:N*T*Cacme,spi", "acme_spi"),
                ("of:N*T*Cacme,spiC*", "acme_spi"),
                ("of:N*T*Cacme,uart", "uart")
            ]
        );
        let file = m.builtin.get("uart").cloned().flatten();
        assert_eq!(file.as_deref(), Some("drivers/tty/serial/uart"));
        assert_eq!(
            (m.builtin.len(), &*m.loaded),
            (1, &["acme_spi".to_string()][..])
        );

        // Without debugfs or config.gz, and with a blob only root may read.
        fs::remove_dir_all(root.join("sys/kernel/debug/pinctrl")).unwrap();
        fs::remove_file(root.join("sys/kernel/debug/gpio")).unwrap();

        fs::remove_file(root.join("sys/kernel/debug/devices_deferred")).unwrap();
        fs::remove_file(root.join("proc/config.gz")).unwrap();
        fs::remove_file(root.join("lib/modules/6.1.0-acme/modules.alias")).unwrap();
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        let snap = parse(&out, at).unwrap();
        assert_eq!(snap.state("/soc/spi@44000000"), State::DeferredUnknown);
        assert_eq!(snap.state("/soc/usb@50000000"), State::DeferredUnknown);
        assert_eq!(
            snap.state("/soc/i2c@40012000"),
            State::Bound(vec!["stm32f7-i2c"])
        );
        assert_eq!(snap.config, None);
        assert_eq!(
            (&*snap.modules.release, &snap.modules.aliases),
            ("6.1.0-acme", &None)
        );
        let fdt = root.join("sys/firmware/fdt");
        fs::set_permissions(&fdt, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads the file whatever its mode; the check only holds for other users.
        if fs::read(&fdt).is_err() {
            let out = walk(&root);
            for shell in shells() {
                assert_eq!(run_sh(shell, &root), out, "{shell:?}");
            }
            let err = parse(&out, at).unwrap_err().to_string();
            assert!(err.contains("root"), "{err}");
        }
        fs::remove_file(&fdt).unwrap();
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        assert!(
            parse(&out, at)
                .unwrap_err()
                .to_string()
                .contains("no /sys/firmware/fdt")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// Over a stand-in `ssh` that checks its arguments: a host starting with `-` stays after `--`.
    #[test]
    fn ssh_host_after_dashes() {
        let root = fake("ssh");
        let host = "-oProxyCommand=touch pwned";
        let fake_ssh = root.join("ssh");
        fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\n[ \"$1\" = -- ] && [ \"$2\" = '{host}' ] && [ \"$3 $4\" = 'sh -s' ] && [ $# = 4 ] \
                 || {{ echo \"bad arguments: $*\" >&2; exit 255; }}\nexec sh -s '{}'\n",
                root.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let ssh_path = fake_ssh.to_str().unwrap();
        assert_eq!(ssh(ssh_path, host, true, SCRIPT).unwrap(), walk(&root));
        let err = ssh(ssh_path, "other", true, SCRIPT)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "ssh other: bad arguments: -- other sh -s");
        // A re-read asks nothing on the terminal.
        let err = ssh(ssh_path, "other", false, SCRIPT)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "ssh other: bad arguments: -o BatchMode=yes -- other sh -s"
        );
        assert_eq!(Target::parse("ssh:-x"), Some(Target::Ssh("-x")));
        assert_eq!(Target::parse("ssh:"), None);
        assert_eq!(Target::parse("ssh:root@"), None);
        assert_eq!(Target::parse("board.dtb"), None);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A login greeting before the walk, a kernel without deferred reasons, and output that is
    /// not the walk.
    #[test]
    fn parse_edges() {
        let at = SystemTime::UNIX_EPOCH;
        let out = b"Welcome\n@devices\n/a\ta.dev\t\n@deferred\na.dev\n\n@config absent\n@fdt\n\xd0";
        let snap = parse(out, at).unwrap();
        assert_eq!(snap.state("/a"), State::Deferred(None));
        assert_eq!(snap.fdt, b"\xd0");
        assert!(parse(b"sh: not found\n", at).is_err());
        assert!(parse(b"@devices\n@fdt\n", at).is_err());
    }

    /// The pin lines of pinmux.c, strict or not, with a hog, and the GPIO lines of gpiolib before
    /// and after 6.5, whose numbers count from the chip's first or from 0.
    #[test]
    fn debugfs_pins() {
        let m = |line: &str| muxed("c", line).unwrap();
        let held = m("pin 9 (PA9): device 4c000000.serial function af7 group PA9");
        assert_eq!(
            (
                held.number,
                held.name.as_str(),
                held.device.as_deref(),
                held.function.as_deref()
            ),
            (9, "PA9", Some("4c000000.serial"), Some("af7"))
        );
        assert_eq!(
            m("pin 13 (PA13): GPIO GPIOA:525").gpio.as_deref(),
            Some("GPIOA:525")
        );
        let free = m("pin 0 (PA0): UNCLAIMED");
        assert_eq!((free.device, free.gpio, free.function), (None, None, None));
        let hog = m("pin 5 (PA5): device soc:pinctrl (HOG) function gpio group PA5");
        assert_eq!(hog.device.as_deref(), Some("soc:pinctrl"));
        let loose = m("pin 3 (GPIO3): (MUX UNCLAIMED) gpio-pinctrl:3");
        assert_eq!(
            (loose.device, loose.gpio.as_deref()),
            (None, Some("gpio-pinctrl:3"))
        );
        let both = m("pin 4 (GPIO4): fe201000.serial (GPIO UNCLAIMED) function alt0 group gpio4");
        assert_eq!(
            (both.device.as_deref(), both.gpio),
            (Some("fe201000.serial"), None)
        );
        assert_eq!(muxed("c", "Pinmux settings per pin"), None);

        let new = Chip::new("gpiochip9: 16 GPIOs, parent: i2c/0-0021, mcp23017, can sleep:");
        assert_eq!((new.parent.as_deref(), new.base), (Some("0-0021"), 0));
        let r = requested(
            &new,
            " gpio-2   (                    |reset               ) out hi ACTIVE LOW",
        );
        let r = r.unwrap();
        assert_eq!(
            (r.offset, r.consumer.as_str(), r.state.as_str()),
            (2, "reset", "out hi ACTIVE LOW")
        );
        assert_eq!(requested(&new, " gpio-0   (PA0                 )"), None);
        let old = Chip::new(
            "gpiochip3: GPIOs 48-63, parent: platform/soc:pin-controller@50002000, GPIOD:",
        );
        assert_eq!(
            (old.parent.as_deref(), old.base),
            (Some("soc:pin-controller@50002000"), 48)
        );
        let r = requested(
            &old,
            " gpio-51  (PD3                 |gpioset             ) out hi ",
        );
        assert_eq!(r.map(|r| (r.offset, r.state)), Some((3, "out hi".into())));
        assert_eq!((new.lines, old.lines), (16, 16));

        // gpiolib's line for a named free line, and the lines of chips that print their own:
        // Qualcomm's TLMM and Marvell's mvebu.
        assert!(super::free(" gpio-0   (PA0                 )"));
        let tlmm = " gpio0   : out high func0 2mA no pull";
        let mvebu = " gpio-5   (reset               ) out hi ";
        assert!(!super::free(tlmm) && !super::free(mvebu) && !super::free(" gpio-0 ("));
        let out = format!(
            "@devices\n@gpio\n\
             gpiochip0: 181 GPIOs, parent: platform/f100000.pinctrl, f100000.pinctrl:\n{tlmm}\n\n\
             gpiochip1: 32 GPIOs, parent: platform/d0018100.gpio, d0018100.gpio:\n{mvebu}\n\n\
             gpiochip2: 16 GPIOs, parent: platform/soc:pinctrl, GPIOA:\n \
             gpio-0   (PA0                 )\n@fdt\n"
        );
        let mut fdt = out.into_bytes();
        fdt.extend_from_slice(FDT);
        let pins = parse(&fdt, SystemTime::UNIX_EPOCH).unwrap().pins;
        let unread: Vec<(&str, u64)> = (pins.unread.iter())
            .map(|c| (c.name.as_str(), c.lines))
            .collect();
        assert_eq!(unread, [("gpiochip0", 181), ("gpiochip1", 32)]);
    }

    /// The board fixture as a live tree: the uart bound, the touch controller deferred, the crc
    /// with a device and no driver, the connector with none; debugfs read when `debugfs`.
    fn board(debugfs: bool) -> Live {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/live");
        let device = |node: &str, name: &str, driver: Option<&str>| Device {
            node: node.into(),
            name: name.into(),
            driver: driver.map(String::from),
        };
        let reason = Some("acme-touch: waiting for regulator".to_string());
        let snap = Snapshot {
            read_at: UNIX_EPOCH,
            fdt: fs::read(fixtures.join("board.dtb")).unwrap(),
            devices: vec![
                device("/soc/crc@3000", "3000.crc", None),
                device("/soc/i2c@2000", "2000.i2c", Some("acme-i2c")),
                device("/soc/i2c@2000/touch@5d", "0-005d", None),
                device("/soc/serial@1000", "1000.serial", Some("acme-uart")),
            ],
            deferred: debugfs.then(|| {
                let name = "0-005d".into();
                vec![Deferred { name, reason }]
            }),
            config: Some("CONFIG_ACME_UART=y\n".into()),
            pins: Default::default(),
            modules: Default::default(),
        };
        let (source, labels) = ("ssh:root@board".into(), HashMap::new());
        Live {
            source,
            snap,
            labels,
            build: None,
            boot: HashMap::new(),
            log: None,
        }
    }

    /// The pins of a controller whose configurations name groups and pins by string: a muxed
    /// pin by the group its mux setting holds, as the tree names it, the rest by the kernel's
    /// name; a controller the tree does not decode keeps the kernel's names and its pins unread.
    #[test]
    fn pins_by_the_names_the_tree_gives() {
        let doc = crate::source::parse(
            r#"/ { periphs: pinctrl@40 { compatible = "amlogic,meson-g12a-periphs-pinctrl";
                sd: sd { mux { groups = "sdcard_clk_c"; function = "sdcard"; }; }; };
            iomuxc: pinctrl@50 { compatible = "fsl,imx8mm-iomuxc";
                uart: uart { fsl,pins = <0x23c 0x4a4 0x4fc 0x0 0x0 0x140>; }; };
            mmc@3 { pinctrl-names = "default"; pinctrl-0 = <&sd>; };
            serial@4 { pinctrl-names = "default"; pinctrl-0 = <&uart>; }; };"#,
        );
        let mut l = board(true);
        let device = |node: &str, name: &str| Device {
            node: node.into(),
            name: name.into(),
            driver: None,
        };
        l.snap.devices = vec![
            device("/pinctrl@40", "40.pinctrl"),
            device("/pinctrl@50", "50.pinctrl"),
            device("/mmc@3", "3.mmc"),
            device("/serial@4", "4.serial"),
        ];
        l.snap.pins.mux = vec![
            muxed(
                "40.pinctrl-periphs",
                "pin 52 (GPIOC_4): device 3.mmc function sdcard group sdcard_clk_c",
            ),
            muxed("40.pinctrl-periphs", "pin 53 (GPIOC_5): UNCLAIMED"),
            muxed(
                "50.pinctrl",
                "pin 143 (MX8MM_IOMUXC_UART2_RXD): device 4.serial",
            ),
        ]
        .into_iter()
        .map(Option::unwrap)
        .collect();
        let undecoded = crate::pin::undecoded(&doc);
        let held = l.held(&doc, &undecoded).unwrap();
        let shown: Vec<String> = (held.iter())
            .map(|(p, h)| format!("{p:?} {}", h.unread.is_some()))
            .collect();
        assert_eq!(
            shown,
            [
                r#"Pin { port: Name(0, Natural("sdcard_clk_c")), pin: 0 } false"#,
                r#"Pin { port: Name(0, Natural("GPIOC_5")), pin: 0 } false"#,
                r#"Pin { port: Pad("MX8MM_IOMUXC_UART2_RXD"), pin: 143 } true"#,
            ]
        );
    }

    /// Which nodes the tree marks and with what, each node's driver lines, and the nodes whose
    /// state a re-read changes.
    #[test]
    fn marks_lines_and_moves() {
        let l = board(true);
        let doc = l.blob().unwrap().doc;
        let node = |p: &str| doc.find_path(p).unwrap();
        let mark = |p: &str| l.mark(node(p));
        // The root, a node without a compatible and a disabled one get no mark.
        for p in ["/", "/chosen", "/soc/spi@4000"] {
            assert_eq!(mark(p), None, "{p}");
        }
        let seen = |state, device: Option<&str>, driver: Option<&str>, reason: Option<&str>| Seen {
            state,
            device: device.map(String::from),
            driver: driver.map(String::from),
            reason: reason.map(String::from),
            build: false,
        };
        let touch = "/soc/i2c@2000/touch@5d";
        let why = "acme-touch: waiting for regulator";
        let cases = [
            (
                "/soc/serial@1000",
                seen(Mark::Bound, Some("1000.serial"), Some("acme-uart"), None),
            ),
            (touch, seen(Mark::Deferred, Some("0-005d"), None, Some(why))),
            (
                "/soc/crc@3000",
                seen(Mark::NoDriver, Some("3000.crc"), None, None),
            ),
            ("/soc/connector", seen(Mark::NoDevice, None, None, None)),
        ];
        for (p, want) in cases {
            assert_eq!(mark(p), Some(want.state), "{p}");
            assert_eq!(l.seen(node(p)), [want], "{p}");
        }
        // Without a kernel build, code may set the node up: no driver is bound, as far as known.
        let crc = &mut l.seen(node("/soc/crc@3000"))[0];
        assert_eq!(crc.words(""), "no driver bound to 3000.crc");
        crc.build = true;
        assert_eq!(crc.words(""), "3000.crc has no driver");
        let blind = board(false);
        let unknown = seen(Mark::Unknown, Some("0-005d"), None, None);
        assert_eq!(blind.seen(node(touch)), [unknown]);
        assert_eq!(blind.mark(node("/soc/serial@1000")), Some(Mark::Bound));
        // The touch controller binds; nothing else moves.
        let mut now = board(true);
        now.snap.devices[2].driver = Some("acme-touch".into());
        now.snap.deferred = Some(Vec::new());
        let moved = now.moved(&l.snap, &doc);
        assert_eq!(moved, [("touch@5d".into(), Mark::Deferred, Mark::Bound)]);
        assert_eq!(
            (l.host(), Mark::NoDevice.word()),
            (Some("board"), "no device")
        );
        let local = Live {
            source: super::FDT.into(),
            ..board(true)
        };
        assert_eq!(local.host(), None);
        assert!(
            l.kconfig_note()
                .ends_with("--build <dtb>; values from /proc/config.gz")
        );
        now.snap.config = None;
        assert!(now.kconfig_note().ends_with("--build <dtb>"));
        let t = l.time();
        assert!(
            t.len() == 8 && t.chars().filter(|&c| c == ':').count() == 2,
            "{t}"
        );
    }

    /// The modules each node's compatibles match by alias, the way modprobe matches them: built
    /// in, loaded, not loaded, or none for a device without a driver; nothing beside a build,
    /// and one status line when the files cannot be read.
    #[test]
    fn modules_by_alias() {
        let mut l = board(true);
        let alias = |a: &str, m: &str| (a.to_string(), m.to_string());
        l.snap.modules = Modules {
            release: "6.1.0".into(),
            aliases: Some(vec![
                alias("of:N*T*Cacme,uart", "uart"),
                alias("of:N*T*Cacme,uar", "not_this"),
                alias("of:N*T*Cacme,touchC*", "touch"),
                alias("of:N*T*Cacme,tou?h", "other"),
                alias("of:N*Tmemory*Cacme,i2c", "not_this"),
                alias("of:NconnectorT*", "by_name"),
                alias("of:NconT*", "not_this"),
                alias("of:N*T*Cusb-c-connector", "tcpm"),
            ]),
            builtin: [("uart".into(), Some("drivers/tty/acme".into()))].into(),
            loaded: vec!["touch".into()],
        };
        let doc = l.blob().unwrap().doc;
        let words = |l: &Live, p: &str| -> Vec<String> {
            let m = l.modules(doc.find_path(p).unwrap());
            m.into_iter().map(|m| m.words).collect()
        };
        let cases: [(&str, &[&str]); 5] = [
            // `of:N*T*Cacme,uar` is no prefix match.
            ("/soc/serial@1000", &["built in, drivers/tty/acme"]),
            (
                "/soc/i2c@2000/touch@5d",
                &["module touch, loaded", "module other, not loaded"],
            ),
            ("/soc/i2c@2000", &[]),
            ("/soc/crc@3000", &["no module on board matches acme,crc"]),
            (
                "/soc/connector",
                &["module by_name, not loaded", "module tcpm, not loaded"],
            ),
        ];
        for (p, want) in cases {
            assert_eq!(words(&l, p), want, "{p}");
        }
        // The first compatible with a match wins: the crc with a fallback, then before it.
        let crc_as = |compatibles: &[&str]| -> Vec<String> {
            let mut crc = doc.find_path("/soc/crc@3000").unwrap().clone();
            let p = crc.props.iter_mut().find(|p| p.name == "compatible");
            p.unwrap().value = (compatibles.iter())
                .map(|s| crate::source::Piece::Str(s.to_string()))
                .collect();
            l.modules(&crc).into_iter().map(|m| m.words).collect()
        };
        assert_eq!(
            crc_as(&["acme,crc", "acme,uart"]),
            ["built in, drivers/tty/acme"]
        );
        assert_eq!(
            crc_as(&["acme,uart", "acme,touch"]),
            ["built in, drivers/tty/acme"]
        );
        assert_eq!(l.modules_note(), None);
        let json = serde_json::to_string(&l.modules(doc.find_path("/soc/crc@3000").unwrap()));
        assert_eq!(json.unwrap(), r#"[{"state":"no_match"}]"#);
        let json = serde_json::to_string(&l.modules(doc.find_path("/soc/serial@1000").unwrap()));
        let want = r#"[{"state":"built_in","name":"uart","file":"drivers/tty/acme"}]"#;
        assert_eq!(json.unwrap(), want);
        l.snap.modules.aliases = None;
        assert_eq!(words(&l, "/soc/crc@3000"), Vec::<String>::new());
        let note = "/lib/modules/6.1.0 cannot be read on board: drivers are named only when bound";
        assert_eq!(l.modules_note().as_deref(), Some(note));
        l.build = Some("board.dtb".into());
        assert_eq!(l.modules_note(), None);
        l.snap.modules.aliases = Some(vec![alias("of:N*T*Cacme,uart", "uart")]);
        assert_eq!(words(&l, "/soc/serial@1000"), Vec::<String>::new());
        // Without a build but with no built-in `of:` alias, as on older kernels, no line says that
        // nothing matches: built-in code may drive the crc.
        (l.build, l.snap.modules.builtin) = (None, HashMap::new());
        assert_eq!(words(&l, "/soc/crc@3000"), Vec::<String>::new());
        assert!(!glob(b"of:N*T*Ca", b"of:NxT(null)Cab") && glob(b"*", b""));
    }

    /// `--build` beside a live tree: the tree is the board's blob, with the build's labels on
    /// it and the build's kernel around it; a blob alone is no build.
    #[test]
    fn beside_a_kernel_build() {
        let dir = crate::build::tests::scratch("live-kernel");
        let (out, st) = (dir.join("out"), dir.join("out/arch/arm/boot/dts/acme"));
        fs::create_dir_all(&st).unwrap();
        fs::create_dir_all(out.join("scripts/dtc")).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        symlink(fixtures.join("dtc"), out.join("scripts/dtc/dtc")).unwrap();
        let config = "#\n# Linux/arm 6.12.0 Kernel Configuration\n#\nCONFIG_GPIO_SHARED=y\n";
        fs::write(out.join(".config"), config).unwrap();
        let dtb = st.join("board.dtb");
        fs::copy(fixtures.join("live/board.dtb"), &dtb).unwrap();
        // The build's own tree, as the stand-in dtc prints it: the uart labelled.
        let annotated = "/dts-v1/;\n/ {\n\tsoc {\n\t\tuart0: serial@1000 {\n\t\t};\n\t};\n};\n";
        fs::write(st.join(".board.dtb.dts.tmp"), annotated).unwrap();
        let cfg = crate::config::Zephyr::default();
        let p = Project::with_live(board(true), &dtb, &cfg).unwrap();
        let alone = Project::with_live(board(true), &fixtures.join("live/board.dtb"), &cfg);
        let mut silent = board(true);
        silent.snap.config = None;
        let built = Project::with_live(silent, &dtb, &cfg).unwrap();
        let blob = Project::open(&fixtures.join("live/board.dtb"), None, &cfg).unwrap();
        // CONFIG_GPIO_SHARED by the running kernel's configuration, else the build's.
        let shared = [&p, &built, &blob].map(Project::gpio_shared);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(shared, [Some(false), Some(true), None]);
        assert!(matches!(p.context, crate::project::Context::Kernel(_)));
        assert_eq!(
            (p.tree, p.dts.as_path()),
            (Tree::Blob, Path::new(super::FDT))
        );
        let uart = p.find("uart0").expect("the build's label");
        assert_eq!(uart.path, "/soc/serial@1000");
        assert!(p.merged_text.contains("model = \"Acme Test Board\""));
        let ctx = crate::report::context(&p, uart, &[]);
        assert_eq!(ctx.driver[0].driver.as_deref(), Some("acme-uart"));
        let err = alone.err().unwrap().to_string();
        assert!(err.starts_with("--build beside ssh:root@board takes a .dtb in a kernel build"));
    }

    /// Both walks over this machine's own /sys and /proc print the same bytes.
    #[test]
    fn this_host() {
        assert_eq!(run_sh(&["sh"], Path::new("")), walk(Path::new("/")));
    }
}
