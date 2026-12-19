//! Decode a Linux kernel's log (dmesg) against its tree: each line of a kind below that names a
//! node, by its device name, its full path or the driver and device pair the line starts with,
//! becomes an [`Explained`] with the reason in plain words. The message texts, in Linux 7.3 and
//! 5.10:
//!
//! - deferred probes: `deferred probe pending: REASON` (drivers/base/dd.c:314, 5.10 dd.c:302
//!   without the reason), the reason `DRIVER: wait for supplier PATH` (base/core.c:1146) or
//!   `DRIVER: supplier DEVICE not ready` (base/core.c:1168), as dd.c:236 joins them;
//! - failed probes: `probe with driver X failed with error -N` (base/dd.c:645), 5.10's
//!   `X: probe of DEVICE failed with error -N` (dd.c:655);
//! - missing supplies: `supply X not found, using dummy regulator` (regulator/core.c:2098, 2459);
//! - `OF:` messages that name a node path, such as `could not find phandle` (of/base.c:1380,
//!   1395, 1412, 1416, of/property.c:55, of/address.c:142, 563);
//! - refused pin claims: `pin P already requested by A; cannot claim for B` (pinctrl/pinmux.c:155,
//!   162; 5.10 pinmux.c:129, 136);
//! - failed clock, reset and phy lookups: a device's line with a failure word and one of those, as
//!   `dev_err_probe` prints it, `error -ENOENT: ...` (base/core.c:5109, 5111), or
//!   `failed to get PHY` (phy/phy-core.c:946);
//! - fw_devlink: `Failed to create device link (0x..) with supplier S for PATH` (base/core.c:2244),
//!   `sync_state() pending due to C` (base/core.c:1859). Its `Fixed dependency cycle(s)`
//!   (base/core.c:135) is left out: the kernel has dealt with it, and a healthy board prints a
//!   dozen.
//!
//! Lines of these kinds that name no node of the tree are counted, not decoded.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::binding;
use crate::check::{Check as Kind, Severity, who};
use crate::explain::{Check, Explained, Loc};
use crate::project::Project;
use crate::source::{Doc, Node};

/// What a log line says about a device or a node, before it is tied to one.
enum Said<'a> {
    Deferred(Option<&'a str>),
    Probe(&'a str, &'a str),
    Supply(&'a str),
    /// The pin, the device that has it and the one the kernel refused it to.
    Pin(&'a str, &'a str, &'a str),
    Lookup(&'static str, &'a str),
    Of(&'a str),
    Link(&'a str),
    Sync(&'a str),
}

/// Every line of `log` that names a node of `p`'s tree, decoded, in log order, and how many
/// lines of the same kinds name none.
pub fn explain(log: &str, p: &Project) -> (Vec<Explained>, usize) {
    // The level `dmesg -r` prints, /dev/kmsg's fields, journalctl's date and host, a timestamp.
    static HEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:<\d+>)?(?:\d+,\d+,\d+,[^;]*;)?",
            r"(?:(?:[A-Z][a-z]{2} [ \d]\d [\d:]{8}|\d{4}-\d\d-\d\dT\S+|\[\s*\d+\.\d+\]) \S+ kernel: )?",
            r"(?:\[\s*\d+\.\d+\] ?|\[[A-Z][a-z]{2} [^\]]+\] ?)?"
        ))
        .unwrap()
    });
    // `DRIVER DEVICE: `, with a network device's name after it.
    static DEVICE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\w.-]+ (\S+?)(?: [\w.-]+)?: (.*)$").unwrap());
    static OLD_PROBE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([\w.-]+): probe of (\S+) failed with error (-?\d+)$").unwrap()
    });

    let names = Names::new(p);
    let (mut out, mut unmatched) = (Vec::new(), 0);
    for (i, raw) in log.lines().enumerate() {
        let line = HEAD.replace(raw.trim_end(), "");
        let (device, said) = if let Some(c) = DEVICE.captures(&line) {
            let (d, m) = (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str());
            match said(m) {
                // The pin controller prints it: the line is about the device it refused.
                Some(Said::Pin(pin, owner, to)) => (to, Said::Pin(pin, owner, to)),
                Some(s) => (d, s),
                None => continue,
            }
        } else if let Some(c) = OLD_PROBE.captures(&line) {
            let (d, m) = (c.get(2).unwrap().as_str(), c.get(1).unwrap().as_str());
            (d, Said::Probe(m, c.get(3).unwrap().as_str()))
        } else if let Some(m) = line.strip_prefix("OF: ") {
            let Some(path) = m.split([' ', '\'', '(', ')']).find(|w| w.starts_with('/')) else {
                continue;
            };
            (path.trim_end_matches([':', ',', '.']), Said::Of(m))
        } else {
            continue;
        };
        let Some(node) = names.node(device) else {
            unmatched += 1;
            continue;
        };
        let e = decode(p, &names, node, device, said);
        let Some(mut e) = e else {
            unmatched += 1;
            continue;
        };
        (e.line, e.raw) = (i + 1, vec![raw.trim_end().to_string()]);
        out.push(e);
    }
    (out, unmatched)
}

/// How many lines name no node, in words: `2 lines name no node of this tree`.
pub fn unmatched(n: usize) -> String {
    match n {
        1 => "1 line names no node of this tree".into(),
        n => format!("{n} lines name no node of this tree"),
    }
}

/// The kind of a device's message `m`, after its `DRIVER DEVICE: ` start.
fn said(m: &str) -> Option<Said<'_>> {
    static PROBE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^probe with driver (\S+) failed with error (-?\d+)$").unwrap()
    });
    static SUPPLY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^supply (\S+) not found, using dummy regulator$").unwrap());
    static PIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^pin (\S+) already requested by (\S+); cannot claim for (\S+)$").unwrap()
    });
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^Failed to create device link \(0x[0-9a-f]+\) with supplier (\S+) for")
            .unwrap()
    });
    static FAILED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:fail\w*|unable|cannot|can't|couldn't|could not|error)\b").unwrap()
    });
    static LOOKUP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(clk|clocks?|resets?|phys?)\b").unwrap());
    fn get<'h>(c: &regex::Captures<'h>, i: usize) -> &'h str {
        c.get(i).map_or("", |m| m.as_str())
    }
    if let Some(r) = m.strip_prefix("deferred probe pending") {
        let r = r.strip_prefix(": ").map(str::trim);
        return Some(Said::Deferred(r.filter(|r| *r != "(reason unknown)")));
    }
    if let Some(s) = m.strip_prefix("sync_state() pending due to ") {
        return Some(Said::Sync(s.trim()));
    }
    if let Some(c) = PROBE.captures(m) {
        return Some(Said::Probe(get(&c, 1), get(&c, 2)));
    }
    if let Some(c) = SUPPLY.captures(m) {
        return Some(Said::Supply(get(&c, 1)));
    }
    if let Some(c) = PIN.captures(m) {
        return Some(Said::Pin(get(&c, 1), get(&c, 2), get(&c, 3)));
    }
    if let Some(c) = LINK.captures(m) {
        return Some(Said::Link(get(&c, 1)));
    }
    let what = LOOKUP.captures(m).filter(|_| FAILED.is_match(m))?;
    let what = match what[1].to_lowercase().as_str() {
        "clk" | "clock" | "clocks" => "clock",
        "reset" | "resets" => "reset",
        _ => "phy",
    };
    Some(Said::Lookup(what, m))
}

/// The node a log line names, by the device name the kernel gave it, read from a live tree or
/// made as the kernel makes it, or by its full path.
struct Names<'a> {
    doc: &'a Doc,
    devices: HashMap<String, String>,
}

impl<'a> Names<'a> {
    fn new(p: &'a Project) -> Self {
        let doc = &p.merged;
        let mut devices: HashMap<String, String> = doc
            .walk()
            .map(|n| (bus_id(doc, n), n.path.clone()))
            .collect();
        let live = p.live.iter().flat_map(|l| &l.snap.devices);
        devices.extend(live.map(|d| (d.name.clone(), d.node.clone())));
        Names { doc, devices }
    }

    /// The node of `name`: a device name or a full path.
    fn node(&self, name: &str) -> Option<&'a Node> {
        static I2C: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(\d+)-([0-9a-f]{4})$").unwrap());
        if name.starts_with('/') {
            return self.doc.find_path(name);
        }
        if let Some(n) = self.devices.get(name) {
            return self.doc.find_path(n);
        }
        // An I2C device, `BUS-ADDRESS`: the child at that address of the bus the alias i2cBUS
        // names. A bus without an alias is numbered as it probes, so its devices are not known.
        let c = I2C.captures(name)?;
        let address = u128::from_str_radix(&c[2], 16).ok()?;
        let aliases = self.doc.find_path("/aliases")?;
        let alias = aliases.prop(&format!("i2c{}", &c[1]))?;
        let bus = self.doc.find_path(alias.strs().next()?)?;
        bus.children.iter().find(|n| {
            let reg = n.prop("reg").and_then(|r| binding::regs(r, Some(bus)));
            reg.and_then(|r| r.first().copied())
                .is_some_and(|(a, _)| a == address)
        })
    }
}

/// The name the kernel gives the device of `n` (`of_device_make_bus_id`, drivers/of/device.c:283):
/// the CPU address of its first reg and its name without the unit address, `40010000.serial`,
/// else its full name, with those of its parents up to one that has such an address before it.
fn bus_id(doc: &Doc, n: &Node) -> String {
    let mut chain = vec![n];
    while let Some((up, _)) = chain[0].path.rsplit_once('/') {
        match doc.find_path(if up.is_empty() { "/" } else { up }) {
            Some(p) if !std::ptr::eq(p, chain[0]) => chain.insert(0, p),
            _ => break,
        }
    }
    let mut name = String::new();
    for i in (1..chain.len()).rev() {
        let node = chain[i];
        // The address translates when every bus above it has ranges.
        let reg = node
            .prop("reg")
            .and_then(|r| binding::regs(r, Some(chain[i - 1])));
        let address = (reg.and_then(|r| r.first().copied()))
            .filter(|_| chain[1..i].iter().all(|b| b.prop("ranges").is_some()))
            .map(|(a, _)| binding::translate(a, &chain[..=i]));
        let part = match address {
            Some(a) => format!("{a:x}.{}", node.name.split('@').next().unwrap_or_default()),
            None => node.name.clone(),
        };
        name = match name.is_empty() {
            true => part,
            false => format!("{part}:{name}"),
        };
        if address.is_some() {
            break;
        }
    }
    name
}

/// What the line says of `node`, the device `device`, in plain words, with what the tree says
/// of it; `None` when what it names besides is not in the tree.
fn decode(p: &Project, names: &Names, node: &Node, device: &str, said: Said) -> Option<Explained> {
    let at = |o: Option<&crate::source::Origin>| o.map(|o| Loc::read(&p.full(&o.file), o.line));
    let status = |n: &Node| Check {
        ok: n.okay(),
        what: format!("{} status \"{}\"", n.reference(), n.status()),
        at: at(n.prop("status").and_then(|s| s.origin.as_ref())),
    };
    // A device's name, as the tree names its node when it has one.
    let named = |d: &str| names.node(d).map_or(d.to_string(), Node::reference);
    let (mut checks, mut prop, mut pin) = (Vec::new(), None, None);
    let (severity, meaning) = match said {
        Said::Deferred(reason) => {
            static SUPPLIER: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^(?:[\w.-]+: )?(?:wait for supplier (/\S*)|supplier (\S+) not ready)$")
                    .unwrap()
            });
            let why = match reason.and_then(|r| SUPPLIER.captures(r)) {
                Some(c) => {
                    let s = c.get(1).or(c.get(2)).unwrap().as_str();
                    checks.extend(names.node(s).map(status));
                    match c.get(1) {
                        Some(_) => format!("waits for supplier {}", named(s)),
                        None => format!("waits for supplier {}, which is not ready", named(s)),
                    }
                }
                None => reason.unwrap_or("reason unknown").to_string(),
            };
            (
                Severity::Error,
                format!("not probed by the end of boot: {why}"),
            )
        }
        Said::Probe(driver, err) => (
            Severity::Error,
            format!("driver {driver} failed to probe it: {}", errno(err)),
        ),
        Said::Supply(id) => {
            let name = format!("{id}-supply");
            checks.push(match node.prop(&name) {
                Some(s) => Check {
                    ok: true,
                    what: format!("{name} = {}", s.raw.trim()),
                    at: at(s.origin.as_ref()),
                },
                None => Check {
                    ok: false,
                    what: format!("{} has no {name}", node.reference()),
                    at: None,
                },
            });
            prop = Some(name);
            let words = format!("supply {id} not found, so the kernel gave it a dummy regulator");
            (Severity::Warning, words)
        }
        Said::Pin(name, owner, _) => {
            // The tree's own conflict on the pin, when it sees one.
            let conflict = p
                .checks
                .iter()
                .find(|c| c.kind == Kind::Conflict && c.message.starts_with(&format!("{name} ")));
            checks.extend(conflict.map(|c| Check {
                ok: false,
                what: format!("{}: {}", who_at(p, &c.node), c.message),
                at: at(c.at.as_ref()),
            }));
            pin = Some(name.to_string());
            let words = format!(
                "pin {name} is {}'s already, so the kernel refused it to this device",
                named(owner)
            );
            (Severity::Error, words)
        }
        Said::Lookup(what, m) => {
            let props = match what {
                "clock" => "clocks",
                "reset" => "resets",
                _ => "phys",
            };
            checks.push(match node.prop(props) {
                Some(s) => Check {
                    ok: true,
                    what: format!("{props} = {}", s.raw.trim()),
                    at: at(s.origin.as_ref()),
                },
                None => Check {
                    ok: false,
                    what: format!("{} has no {props}", node.reference()),
                    at: None,
                },
            });
            prop = Some(props.to_string());
            static ERROR: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^error (-[A-Z_]+|-\d+): ").unwrap());
            let words = match ERROR.captures(m) {
                Some(c) => format!("{} ({})", &m[c[0].len()..], errno(&c[1])),
                None => m.to_string(),
            };
            (Severity::Error, format!("a {what} lookup failed: {words}"))
        }
        Said::Of(m) => (Severity::Warning, of_words(m, node)),
        Said::Link(supplier) => (
            Severity::Warning,
            format!(
                "fw_devlink could not link it to its supplier {}",
                named(supplier)
            ),
        ),
        Said::Sync(consumer) => (
            Severity::Note,
            format!("sync_state() waits for its consumer {}", named(consumer)),
        ),
    };
    Some(Explained {
        line: 0,
        raw: Vec::new(),
        symbol: device.to_string(),
        meaning,
        node: Some(node.path.clone()),
        labels: node.labels.clone(),
        prop,
        used_at: None,
        checks,
        fix: None,
        severity: Some(severity),
        pin,
    })
}

/// The node at `path` as the Problems list names it.
fn who_at(p: &Project, path: &str) -> String {
    p.merged
        .find_path(path)
        .map_or(path.to_string(), |n| who(n).to_string())
}

/// An `OF:` message in plain words, the node's path in it as the tree names the node.
fn of_words(m: &str, node: &Node) -> String {
    let m = m.replacen(&format!("{}: ", node.path), "", 1);
    let words = [
        (
            "could not find phandle",
            "a phandle in it points to no node",
        ),
        ("Missing device_type", "it has no device_type"),
        (
            "Bad cell count",
            "its reg does not split by its parent's #address-cells and #size-cells",
        ),
        ("with a value", "a boolean property in it has a value"),
    ];
    match words.iter().find(|(k, _)| m.contains(k)) {
        Some((_, w)) => w.to_string(),
        None => m.replace(&node.path, &node.reference()),
    }
}

/// An error number as the kernel prints it, `-22` or `-EINVAL`, with its name and meaning.
fn errno(e: &str) -> String {
    const NAMES: [(i32, &str, &str); 22] = [
        (1, "EPERM", "not permitted"),
        (2, "ENOENT", "not found"),
        (5, "EIO", "I/O error"),
        (6, "ENXIO", "no such device or address"),
        (11, "EAGAIN", "try again"),
        (12, "ENOMEM", "out of memory"),
        (13, "EACCES", "permission denied"),
        (16, "EBUSY", "busy"),
        (17, "EEXIST", "already exists"),
        (19, "ENODEV", "no such device"),
        (22, "EINVAL", "invalid argument"),
        (28, "ENOSPC", "no space left"),
        (34, "ERANGE", "out of range"),
        (38, "ENOSYS", "not implemented"),
        (61, "ENODATA", "no data"),
        (62, "ETIME", "timer expired"),
        (71, "EPROTO", "protocol error"),
        (95, "EOPNOTSUPP", "not supported"),
        (110, "ETIMEDOUT", "timed out"),
        (121, "EREMOTEIO", "no answer on the bus"),
        (517, "EPROBE_DEFER", "probe deferred"),
        (524, "ENOTSUPP", "not supported"),
    ];
    let e = e.trim_start_matches('-');
    match NAMES
        .iter()
        .find(|(n, name, _)| *name == e || n.to_string() == e)
    {
        Some((n, name, words)) => format!("-{n} ({name}, {words})"),
        None => format!("-{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The log fixture board, checked as the explorer checks it, dtc left out.
    fn board() -> Project {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/dmesg/board.dtb"
        );
        let cfg = crate::config::Zephyr::default();
        let mut p = Project::open(std::path::Path::new(dtb), None, &cfg).unwrap();
        drop(p.check());
        p
    }

    /// The one line `log` decodes on the fixture board.
    fn one(log: &str) -> Explained {
        let (found, unmatched) = explain(log, &board());
        assert_eq!((found.len(), unmatched), (1, 0), "{log}: {found:#?}");
        found.into_iter().next().unwrap()
    }

    fn failed(e: &Explained) -> Vec<&str> {
        let failed = e.checks.iter().filter(|c| !c.ok);
        failed.map(|c| c.what.as_str()).collect()
    }

    /// One line as plain dmesg prints it, without timestamps, with `dmesg -r`'s level, as
    /// /dev/kmsg holds it and as journalctl -k prints it in three of its formats.
    #[test]
    fn formats() {
        let line = "dwc2 49000000.usb: supply vusb_d not found, using dummy regulator";
        for head in [
            "[    0.807112] ",
            "",
            "<4>[    0.807112] ",
            "4,412,807112,-;",
            "Dec 19 12:00:01 board kernel: ",
            "2026-12-19T12:00:01+0100 board kernel: ",
            "[    0.807112] board kernel: ",
            "[Sat Dec 19 12:00:01 2026] ",
        ] {
            let e = one(&format!("{head}{line}"));
            assert_eq!(e.node.as_deref(), Some("/soc/usb@49000000"), "{head}");
            assert_eq!(e.raw, [format!("{head}{line}")]);
        }
        // /dev/kmsg's lines after a message hold its fields.
        let kmsg =
            format!("4,412,807112,-;{line}\n SUBSYSTEM=platform\n DEVICE=+platform:49000000.usb\n");
        assert_eq!(explain(&kmsg, &board()).0.len(), 1);
    }

    #[test]
    fn deferred_probe() {
        let e = one(
            "[    9.512071] platform 1-005d: deferred probe pending: acme-touch: wait for supplier /soc/i2c@40012000/pmic@33/regulators/ldo1",
        );
        assert_eq!(e.node.as_deref(), Some("/soc/i2c@40012000/touch@5d"));
        assert_eq!(e.symbol, "1-005d");
        assert_eq!(e.severity, Some(Severity::Error));
        assert_eq!(
            e.meaning,
            "not probed by the end of boot: waits for supplier &ldo1"
        );
        let e = one(
            "platform 40010000.serial: deferred probe pending: platform: supplier 58009000.crc not ready",
        );
        assert_eq!(
            e.meaning,
            "not probed by the end of boot: waits for supplier &crc, which is not ready"
        );
        assert_eq!(failed(&e), ["&crc status \"disabled\""]);
        // Other reasons as the driver gives them; none from Linux 5.10.
        let e = one("acme-eth 5800a000.ethernet: deferred probe pending: acme-eth: PHY not found");
        assert_eq!(
            e.meaning,
            "not probed by the end of boot: acme-eth: PHY not found"
        );
        let e = one("[    7.100122] platform 49000000.usb: deferred probe pending");
        assert_eq!(e.meaning, "not probed by the end of boot: reason unknown");
        let e = one("platform 49000000.usb: deferred probe pending: (reason unknown)");
        assert_eq!(e.meaning, "not probed by the end of boot: reason unknown");
    }

    #[test]
    fn probe_failed() {
        let e = one(
            "[    1.024513] acme-uart 40010000.serial: probe with driver acme-uart failed with error -22",
        );
        assert_eq!(e.node.as_deref(), Some("/soc/serial@40010000"));
        assert_eq!(
            e.meaning,
            "driver acme-uart failed to probe it: -22 (EINVAL, invalid argument)"
        );
        // Linux 5.10 names the driver first.
        let e = one("[    1.024513] acme-touch: probe of 1-005d failed with error -121");
        assert_eq!(e.labels, ["touch"]);
        assert_eq!(
            e.meaning,
            "driver acme-touch failed to probe it: -121 (EREMOTEIO, no answer on the bus)"
        );
    }

    #[test]
    fn missing_supply() {
        let e =
            one("[    0.807112] dwc2 49000000.usb: supply vusb_d not found, using dummy regulator");
        assert_eq!(e.severity, Some(Severity::Warning));
        assert_eq!(
            e.meaning,
            "supply vusb_d not found, so the kernel gave it a dummy regulator"
        );
        assert_eq!(failed(&e), ["&usbotg has no vusb_d-supply"]);
        assert_eq!(e.prop.as_deref(), Some("vusb_d-supply"));
        // The tree gives one, so the regulator is what is missing.
        let e = one("acme-touch 1-005d: supply vdd not found, using dummy regulator");
        assert!(
            e.checks[0].ok && e.checks[0].what == "vdd-supply = <&ldo1>",
            "{:?}",
            e.checks
        );
    }

    #[test]
    fn of_messages() {
        let e = one("[    0.031822] OF: /soc/serial@4c000000: could not find phandle 7");
        assert_eq!(e.node.as_deref(), Some("/soc/serial@4c000000"));
        assert_eq!(e.meaning, "a phandle in it points to no node");
        let e = one("OF: Bad cell count for /soc/i2c@40012000/pmic@33");
        assert_eq!(
            e.meaning,
            "its reg does not split by its parent's #address-cells and #size-cells"
        );
        let e = one("OF: /soc/serial@40010000: could not get #dma-cells for /soc/rcc@50000000");
        assert_eq!(e.meaning, "could not get #dma-cells for /soc/rcc@50000000");
        // A machine line names no node, and a path the tree lacks counts.
        let p = board();
        assert_eq!(explain("OF: fdt: Machine model: Acme Log Board", &p).1, 0);
        assert_eq!(
            explain("OF: /soc/gone@0: could not find phandle 7", &p).1,
            1
        );
    }

    /// The pin the kernel refused is the conflict the tree shows: said on its row in Problems.
    #[test]
    fn refused_pin() {
        let log = "[    0.990127] stm32mp135-pinctrl soc:pinctrl@50002000: pin PA9 already requested by 5a000000.dcmipp; cannot claim for 4c000000.serial\n";
        let mut p = board();
        let (found, _) = explain(log, &p);
        let e = &found[0];
        assert_eq!(e.node.as_deref(), Some("/soc/serial@4c000000"));
        assert_eq!(
            e.meaning,
            "pin PA9 is &dcmipp's already, so the kernel refused it to this device"
        );
        assert_eq!(failed(e), ["dcmipp: PA9 is also usart1's pin (AF7)"]);
        assert_eq!(e.pin.as_deref(), Some("PA9"));
        p.explained = Some(Ok(found));
        let rows = crate::report::problems(&p).rows;
        assert_eq!(
            rows.len(),
            1,
            "{:?}",
            rows.iter().map(|r| &r.message).collect::<Vec<_>>()
        );
        assert!(
            rows[0]
                .why
                .ends_with(" The kernel refused it too: dmesg:1."),
            "{}",
            rows[0].why
        );
    }

    #[test]
    fn failed_lookups() {
        let e =
            one("[    1.300410] acme-eth 5800a000.ethernet: error -ENOENT: failed to get reset");
        assert_eq!(
            e.meaning,
            "a reset lookup failed: failed to get reset (-2 (ENOENT, not found))"
        );
        assert!(
            e.checks[0].ok && e.checks[0].what == "resets = <&rcc 0x03>",
            "{:?}",
            e.checks
        );
        let e = one("acme-uart 4c000000.serial: Failed to get clk: -2");
        assert_eq!(e.meaning, "a clock lookup failed: Failed to get clk: -2");
        assert_eq!(failed(&e), ["&usart1 has no clocks"]);
        let e = one(
            "acme-otg 49000000.usb: error -EPROBE_DEFER: failed to get PHY /soc/usbphyc:usb2-phy",
        );
        assert_eq!(failed(&e), ["&usbotg has no phys"]);
        // Other words that are not about a failed lookup.
        let p = board();
        assert!(
            explain(
                "acme-eth 5800a000.ethernet: Active PHY interface: RMII (4)",
                &p
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn fw_devlink() {
        let e = one(
            "[    2.115800] acme-touch 1-005d: Failed to create device link (0x180) with supplier 1-0033 for /soc/i2c@40012000/touch@5d",
        );
        assert_eq!(
            e.meaning,
            "fw_devlink could not link it to its supplier &pmic"
        );
        assert_eq!(e.severity, Some(Severity::Warning));
        let e = one("[   31.004921] acme-pmic 1-0033: sync_state() pending due to 1-005d");
        assert_eq!(e.meaning, "sync_state() waits for its consumer &touch");
        assert_eq!(e.severity, Some(Severity::Note));
        // A cycle the kernel fixed is no problem.
        let cycle =
            "/soc/dcmipp@5a000000: Fixed dependency cycle(s) with /soc/i2c@40012000/touch@5d";
        assert_eq!(explain(cycle, &board()), (Vec::new(), 0));
    }

    #[test]
    fn garbage_and_empty() {
        let p = board();
        assert_eq!(explain("", &p), (Vec::new(), 0));
        let garbage = "\u{fffd}\u{fffd}PK\u{3}\u{4}\n:::\n[ 0.1]\n<3>\n9,9,9,-;\nfoo bar: baz\n";
        assert_eq!(explain(garbage, &p), (Vec::new(), 0));
    }

    /// Another board's log names none of this tree's devices: they are counted.
    #[test]
    fn another_board() {
        let log = "[    1.208810] imx-uart 30860000.serial: probe with driver imx-uart failed with error -22\n\
                   [    1.311400] fec 30be0000.ethernet: supply phy not found, using dummy regulator\n\
                   [    9.810002] platform 2-0050: deferred probe pending: at24: supplier 2-0051 not ready\n\
                   [    9.900000] Freeing unused kernel memory: 1024K\n";
        assert_eq!(explain(log, &board()), (Vec::new(), 3));
        assert_eq!(unmatched(3), "3 lines name no node of this tree");
    }

    #[test]
    fn names() {
        let p = board();
        let n = Names::new(&p);
        let path = |d: &str| n.node(d).map(|n| n.path.as_str());
        assert_eq!(path("soc:pinctrl@50002000"), Some("/soc/pinctrl@50002000"));
        assert_eq!(
            path("50002000.gpio"),
            Some("/soc/pinctrl@50002000/gpio@50002000")
        );
        assert_eq!(path("1-0033"), Some("/soc/i2c@40012000/pmic@33"));
        assert_eq!(path("ldo1"), None);
        // No alias numbers a bus 2.
        assert_eq!(path("2-0033"), None);
        assert_eq!(errno("-EBUSY"), "-16 (EBUSY, busy)");
        assert_eq!(errno("-4095"), "-4095");
    }
}
