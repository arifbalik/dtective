//! Two enabled nodes that claim one thing: a pin, an address range, an interrupt or a DMA
//! channel. Pins come from GPIO specifiers and from the pinctrl states a node selects.

use std::collections::HashMap;
use std::hash::Hash;

use crate::binding::{self, Binding};
use crate::check::{Check, Problem, Severity, place, who};
use crate::pin::{self, Pin, Port, number};
use crate::source::{Cell, Doc, Node, Property};

/// One node's hold on a pin.
#[derive(Debug, Clone)]
pub struct Claim<'a> {
    pub pin: Pin,
    pub node: &'a Node,
    /// The node and every node above it have status okay.
    pub enabled: bool,
    /// The property that claims the pin: `pinctrl-N`, or a GPIO property such as `cs-gpios`.
    pub prop: &'a Property,
    /// The pinctrl state's name; `None` for a GPIO.
    pub state: Option<String>,
    /// The pin's function in that state, such as `TX`, when known.
    pub function: Option<String>,
    /// The claim is read from a kernel tree.
    pub linux: bool,
    /// Whether the kernel's gpiolib-shared.c shares the line among the nodes that name it, which it
    /// does for a GPIO of two cells outside a hog on a kernel built with CONFIG_GPIO_SHARED;
    /// `None` for such a GPIO when the kernel's configuration is unknown.
    pub shared: Option<bool>,
}

impl Claim<'_> {
    /// Whether the claim holds while the device runs: a GPIO, or the default pinctrl state.
    pub fn runtime(&self) -> bool {
        self.state.as_deref().is_none_or(|s| s == "default")
    }

    /// The node as people name it: its first label, else its name.
    pub fn who(&self) -> &str {
        who(self.node)
    }

    /// How the node uses the pin: its function, else the property.
    pub fn what(&self) -> &str {
        self.function.as_deref().unwrap_or(&self.prop.name)
    }
}

/// Every pin claim in `doc`, enabled or not, in pin order. `functions` names Nordic pin functions
/// by number (see [`pin::nrf_functions`]) and `written` gives a property as its file writes it,
/// for the macros that name other pins' functions; without them a claim has no function.
/// `linux` reads the pins as a kernel tree lays them out (see [`pin::Map::new`]), and its
/// default pinctrl states only; `shares` says whether the kernel has CONFIG_GPIO_SHARED, `None`
/// when unknown.
pub fn claims<'a>(
    doc: &'a Doc,
    functions: &HashMap<u64, String>,
    written: &dyn Fn(&Property) -> Option<String>,
    linux: bool,
    shares: Option<bool>,
) -> Vec<Claim<'a>> {
    let all = nodes(doc);
    let map = pin::Map::new(doc, linux);
    let mut out = Vec::new();
    for (chain, enabled) in &all {
        let node = chain[chain.len() - 1];
        let mut claim = |pin, prop, state, function, shared| {
            out.push(Claim {
                pin,
                node,
                enabled: *enabled,
                prop,
                state,
                function,
                linux,
                shared,
            })
        };
        let hog = node.prop("gpio-hog").is_some();
        for p in &node.props {
            // The kernel also reads the older `gpio` and `-gpio` forms (of_find_gpio).
            let old = linux && (p.name == "gpio" || p.name.ends_with("-gpio"));
            if p.name == "gpios" || p.name.ends_with("-gpios") || old {
                for (ctrl, spec) in gpios(doc, p, chain) {
                    if let Some(pin) = map.line(ctrl, &spec) {
                        let gpiolib = linux && !hog && spec.len() == 2;
                        claim(
                            pin,
                            p,
                            None,
                            None,
                            if gpiolib { shares } else { Some(false) },
                        );
                    }
                }
            }
            let Some(i) = p.name.strip_prefix("pinctrl-") else {
                continue;
            };
            let names = node.prop("pinctrl-names");
            let state = i.parse::<usize>().ok().and_then(|i| names?.strs().nth(i));
            let state = state.unwrap_or(&p.name).to_string();
            // A kernel tree's sleep, idle and other states are not claims.
            if linux && state != "default" {
                continue;
            }
            for config in p.refs().into_iter().filter_map(|r| binding::target(doc, r)) {
                for (pin, function) in map.pinctrl(doc, config, functions, written) {
                    claim(pin, p, Some(state.clone()), function, Some(false));
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.pin, a.node.row).cmp(&(&b.pin, b.node.row)));
    out
}

/// The controller and specifier of each entry of GPIO property `p`, its line first; a hog's
/// `gpios` has no phandle and names pins of its parent.
fn gpios<'a>(doc: &'a Doc, p: &Property, chain: &[&'a Node]) -> Vec<(&'a Node, Vec<u64>)> {
    let node = chain[chain.len() - 1];
    let parent = chain.len().checked_sub(2).map(|i| chain[i]);
    match parent.filter(|_| node.prop("gpio-hog").is_some()) {
        Some(ctrl) => {
            let n = binding::num(ctrl, "#gpio-cells").unwrap_or(2).max(1) as usize;
            let cells: Vec<&Cell> = binding::cells(p).collect();
            let pins = cells.chunks(n).filter(|c| number(c[0]).is_some());
            pins.map(|c| (ctrl, c.iter().filter_map(|c| number(c)).collect()))
                .collect()
        }
        // A GPIO property's cells count by #gpio-cells, whatever its name ends in.
        None => binding::specifiers(p, doc, Some(&gpio_space()), &|_| None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| {
                let spec: Option<Vec<u64>> = e.cells.iter().map(number).collect();
                let (ctrl, spec) = through_maps(doc, e.target, spec?)?;
                spec.first()?;
                Some((ctrl, spec))
            })
            .collect(),
    }
}

fn gpio_space() -> binding::PropSpec {
    binding::PropSpec {
        specifier_space: Some("gpio".into()),
        ..Default::default()
    }
}

/// `spec` on `ctrl` followed through each `gpio-map` nexus, as edtlib's `_map` does: the row
/// whose child specifier equals `spec` under `gpio-map-mask` gives the parent and its specifier,
/// with the `gpio-map-pass-thru` bits taken from `spec`. `None` when no row matches, or after
/// more nexus nodes than a tree can chain without a loop.
fn through_maps<'a>(
    doc: &'a Doc,
    mut ctrl: &'a Node,
    mut spec: Vec<u64>,
) -> Option<(&'a Node, Vec<u64>)> {
    for _ in 0..=doc.walk().count() {
        let Some(map) = ctrl.prop("gpio-map") else {
            return Some((ctrl, spec));
        };
        let bits = |name: &str, default: u64| -> Vec<u64> {
            let cells: Vec<u64> = ctrl
                .prop(name)
                .map(|p| binding::cells(p).filter_map(number).collect())
                .unwrap_or_default();
            (0..spec.len())
                .map(|i| *cells.get(i).unwrap_or(&default))
                .collect()
        };
        let (mask, pass) = (
            bits("gpio-map-mask", u64::MAX),
            bits("gpio-map-pass-thru", 0),
        );
        let masked = spec.iter().zip(&mask).map(|(s, m)| Some(s & m));
        let cells: Vec<&Cell> = binding::cells(map).collect();
        let mut i = 0;
        let found = loop {
            let start = i + spec.len() + 1;
            let Some(Cell::Ref(r)) = cells.get(start - 1) else {
                return None;
            };
            let parent = binding::target(doc, r)?;
            let n = binding::num(parent, "#gpio-cells")? as usize;
            let row = cells.get(start..start + n)?;
            if cells[i..start - 1]
                .iter()
                .map(|c| number(c))
                .eq(masked.clone())
            {
                let row: Vec<u64> = row.iter().map(|c| number(c)).collect::<Option<_>>()?;
                let out = row.iter().enumerate().map(|(k, v)| {
                    let j = (spec.len() + k).checked_sub(row.len());
                    let at = |c: &[u64]| j.and_then(|j| c.get(j)).copied().unwrap_or(0);
                    let (p, s) = (at(&pass), at(&spec));
                    (v & !p) | (s & p)
                });
                break (parent, out.collect());
            }
            i = start + n;
        };
        (ctrl, spec) = found;
    }
    None
}

/// The interrupts of the last node of `chain`: each one's controller, the cells that pick the
/// line with flags and priority left out, the property, and whether the controller is a GIC,
/// whose line is a type and a number, by its binding or else its compatible. `binding_of` gives the controller's binding, for the names
/// of its cells.
pub fn interrupts<'a>(
    doc: &'a Doc,
    chain: &[&'a Node],
    binding_of: &dyn Fn(&Node) -> Option<Binding>,
) -> Vec<(&'a Node, Vec<u64>, &'a Property, bool)> {
    let n = chain[chain.len() - 1];
    let mut lines: Vec<(&Node, Vec<u64>, &Property)> = Vec::new();
    if let Some(p) = n.prop("interrupts-extended") {
        for e in binding::specifiers(p, doc, None, &|_| None).unwrap_or_default() {
            let cells = e.cells.iter().filter_map(number).collect();
            lines.push((e.target, cells, p));
        }
    } else if let Some(p) = n.prop("interrupts") {
        let ctrl = binding::interrupt_parent(chain, doc);
        let w = ctrl
            .and_then(|c| binding::num(c, "#interrupt-cells"))
            .unwrap_or(0) as usize;
        let cells: Vec<u64> = binding::cells(p).filter_map(number).collect();
        for c in cells.chunks(w.max(1)).filter(|_| w > 0) {
            lines.extend(ctrl.map(|ctrl| (ctrl, c.to_vec(), p)));
        }
    }
    let mut out = Vec::new();
    for (ctrl, cells, p) in lines {
        let names = binding_of(ctrl)
            .and_then(|b| b.cells("interrupt"))
            .unwrap_or_default();
        let keep = |(i, _): &(usize, &u64)| {
            names
                .get(*i)
                .is_none_or(|n| !n.starts_with("priority") && n != "flags")
        };
        let line = cells.iter().enumerate().filter(keep).map(|(_, v)| *v);
        let gic = names.starts_with(&["type".into(), "irq".into()])
            || ctrl.compatibles().any(|c| c.starts_with("arm,gic"));
        out.push((ctrl, line.collect(), p, gic));
    }
    out
}

/// Every node under `/` with its chain from the root, and whether it and every node above it
/// have status okay.
pub fn nodes(doc: &Doc) -> Vec<(Vec<&Node>, bool)> {
    fn walk<'a>(
        n: &'a Node,
        chain: &mut Vec<&'a Node>,
        okay: bool,
        out: &mut Vec<(Vec<&'a Node>, bool)>,
    ) {
        let okay = okay && n.okay();
        chain.push(n);
        out.push((chain.clone(), okay));
        for c in &n.children {
            walk(c, chain, okay, out);
        }
        chain.pop();
    }
    let mut out = Vec::new();
    for top in doc.nodes.iter().filter(|n| n.path == "/") {
        walk(top, &mut Vec::new(), true, &mut out);
    }
    out
}

/// The pairs of `claims` on one pin by two enabled nodes while they run, the later node's
/// second.
pub fn conflicts<'a, 'c>(
    doc: &'a Doc,
    claims: &'c [Claim<'a>],
) -> Vec<(&'c Claim<'a>, &'c Claim<'a>)> {
    let all = shared(doc, claims).into_iter();
    all.filter(|s| s.2.is_none())
        .map(|(a, b, _)| (a, b))
        .collect()
}

/// As [`conflicts`], each pair with why a board shares the pin on purpose when it does. A board
/// may offer one LED both as a GPIO LED and as a PWM LED for an application to use one of the
/// two, so a gpio-leds child and the PWM controller a pwm-leds child drives may share a pin.
/// NEORV32's GPIO has an input port and an output port under the same numbers (gpio_neorv32.c),
/// so a gpio-keys child reads an input that a gpio-leds child does not drive. The kernel's
/// regulators may share one enable GPIO, also with a hog, and a few other drivers ask for a line
/// the same way. A kernel built with CONFIG_GPIO_SHARED shares every [`Claim::shared`] line, and
/// any kernel requests a line once for two nodes of one device: USB hub peers, and an SDIO card
/// with the power sequence of its host.
pub fn shared<'a, 'c>(
    doc: &'a Doc,
    claims: &'c [Claim<'a>],
) -> Vec<(&'c Claim<'a>, &'c Claim<'a>, Option<&'static str>)> {
    let pwm_leds: Vec<&str> = (doc.walk())
        .filter(|n| n.okay() && parent_is(doc, n, "pwm-leds"))
        .filter_map(|n| n.prop("pwms"))
        .flat_map(Property::refs)
        .filter_map(|r| Some(binding::target(doc, r)?.path.as_str()))
        .collect();
    let led = |c: &Claim| parent_is(doc, c.node, "gpio-leds");
    let pwm = |c: &Claim| pwm_leds.contains(&c.node.path.as_str());
    let key = |c: &Claim| parent_is(doc, c.node, "gpio-keys");
    let neorv32 = |c: &Claim| match &c.pin.port {
        Port::Other(row, _) => {
            (doc.node_at(*row)).is_some_and(|n| n.compatibles().any(|x| x == "neorv32,gpio"))
        }
        _ => false,
    };
    // The kernel's regulators ask for their enable GPIO as one others may share
    // (GPIOD_FLAGS_BIT_NONEXCLUSIVE), and the regulator core shares it among them: fixed.c reads
    // `gpio`, other drivers such as enable-gpios, maxim,ena-gpios or samsung,ext-control-gpios.
    // A hog holds its line from the start, and such a request still gets it.
    let enable = |c: &Claim| {
        let n = c.node;
        let regulator =
            n.prop("regulator-name").is_some() || n.compatibles().any(|y| y.contains("regulator"));
        let fixed = n.compatibles().any(|y| y == "regulator-fixed");
        let name = c.prop.name.as_str();
        let named = name.contains("ena") || name.contains("ext-control");
        c.linux && regulator && (named || fixed && matches!(name, "gpio" | "gpios"))
    };
    // Other drivers ask the same way: LAN8814 PHYs for coma mode (micrel.c), VSC8584 PHYs for
    // load-save, Aspeed's FSI master for its routing jumper, MIPI DBI panels for D/C, and TI's
    // PCM3168A and TLV320AIC3x codecs for their reset.
    let asks = |c: &Claim| {
        let any = |l: &[&str]| c.node.compatibles().any(|y| l.contains(&y));
        let reset = [
            "ti,pcm3168a",
            "ti,tlv320aic3x",
            "ti,tlv320aic33",
            "ti,tlv320aic3007",
            "ti,tlv320aic3104",
            "ti,tlv320aic3106",
        ];
        c.linux
            && match c.prop.name.as_str() {
                "coma-mode-gpios" | "load-save-gpios" | "fsi-routing-gpios" => true,
                "dc-gpios" => any(&["panel-mipi-dbi-spi"]),
                "reset-gpios" => any(&reset),
                _ => false,
            }
    };
    let hog = |c: &Claim| c.linux && c.node.prop("gpio-hog").is_some();
    // `x`'s property `name` points at `y`, by reference or, in a blob, by phandle number.
    let points = |x: &Node, name: &str, y: &Node| {
        let Some(p) = x.prop(name) else { return false };
        let number = |p: &Property| binding::cells(p).find_map(number);
        let to = |r| binding::target(doc, r).is_some_and(|t| t.path == y.path);
        p.refs().into_iter().any(to) || y.prop("phandle").is_some_and(|q| number(q) == number(p))
    };
    // onboard_usb_dev_pdevs.c makes one device of two peer hubs. pwrseq_simple.c resets the card
    // under the host that names it, and the card's own driver never asks for the line.
    let peers = |a: &Claim, b: &Claim| points(a.node, "peer-hub", b.node);
    let pwrseq = |a: &Claim, b: &Claim| {
        binding::parent(doc, b.node).is_some_and(|h| points(h, "mmc-pwrseq", a.node))
    };
    let used = claims.iter().filter(|c| c.enabled && c.runtime());
    let mut all = pairs(used.clone().map(|c| (&c.pin, c)), |c| c.node);
    // gpiolib refuses a line's second request whatever muxes the pin, so on a kernel tree the
    // GPIO lines pair among themselves too, where a node's pinctrl claim stood for it.
    if claims.first().is_some_and(|c| c.linux) {
        let lines = pairs(
            used.filter(|c| c.state.is_none()).map(|c| (&c.pin, c)),
            |c| c.node,
        );
        let has = |(a, b): &(&Claim, &Claim)| {
            (all.iter()).any(|(c, d)| std::ptr::eq(*a, *c) && std::ptr::eq(*b, *d))
        };
        let new: Vec<_> = lines.into_iter().filter(|p| !has(p)).collect();
        all.extend(new);
        all.sort_by(|a, b| a.0.pin.cmp(&b.0.pin));
    }
    // A pinctrl state that makes the pin a GPIO sets it up for the node that uses it as one.
    let gpio_mode = |c: &Claim| c.state.is_some() && c.function.as_deref() == Some(pin::GPIO);
    let gpio = |c: &Claim| c.state.is_none();
    all.retain(|(a, b)| !(gpio_mode(a) && gpio(b) || gpio(a) && gpio_mode(b)));
    // A kernel pin muxed to a GPIO function that its driver lets two devices mux.
    let gpio_function = |c: &Claim| pin::gpio_function(doc, &c.pin, c.function.as_deref());
    all.retain(|(a, b)| !(gpio_function(a) && gpio_function(b)));
    // A pin controller that is not strict lets a GPIO consumer request a pin that another
    // device muxed (pin_request, pinmux.c), and the kernel's that tie their GPIO lines to pins
    // by name are not.
    let loose = |c: &Claim| c.linux && matches!(c.pin.port, Port::Name(..));
    all.retain(|(a, b)| !(loose(a) && gpio(a) != gpio(b)));
    // The kernel sets a fixed clock up at boot (CLK_OF_DECLARE, clk-fixed-rate.c) and marks its
    // node populated (of_clk_init, clk.c), so no device of it selects its pinctrl state.
    let early = |c: &Claim| {
        c.linux && c.state.is_some() && c.node.compatibles().any(|y| y == "fixed-clock")
    };
    all.retain(|(a, b)| !(early(a) || early(b)));
    let why = |a: &Claim, b: &Claim| match () {
        _ if led(a) && pwm(b) || pwm(a) && led(b) => Some("one LED as GPIO or PWM"),
        _ if neorv32(a) && (key(a) && led(b) || led(a) && key(b)) => {
            Some("a key reads the input port, an LED drives the output port")
        }
        _ if enable(a) && enable(b) => Some("regulators share an enable GPIO"),
        _ if hog(a) && enable(b) || enable(a) && hog(b) => Some("a regulator shares a hog's line"),
        _ if (asks(a) || enable(a)) && (asks(b) || enable(b)) => {
            Some("both drivers share the line")
        }
        _ if a.linux && (peers(a, b) || peers(b, a)) => Some("peer hubs are one device"),
        _ if a.linux && (pwrseq(a, b) || pwrseq(b, a)) => {
            Some("the card's power sequence holds the line")
        }
        _ if shares(doc, a, b) == Some(true) => Some("the kernel shares the line"),
        _ => None,
    };
    all.into_iter().map(|(a, b)| (a, b, why(a, b))).collect()
}

/// Whether gpiolib-shared.c shares the line of `a` and `b`, `None` when that turns on a kernel
/// configuration dtective does not have. Each node gets a proxy of the line, which refuses a
/// second direction: a key reads its line, other users drive theirs.
fn shares(doc: &Doc, a: &Claim, b: &Claim) -> Option<bool> {
    let key = |c: &Claim| parent_is(doc, c.node, "gpio-keys");
    let no = [a.shared, b.shared].contains(&Some(false)) || key(a) != key(b);
    if no {
        Some(false)
    } else {
        a.shared.and(b.shared)
    }
}

/// The conflicts between enabled nodes in `doc`: a pin two nodes use while they run, overlapping
/// registers, a shared interrupt or DMA channel. `binding_of` gives a node's binding, for the
/// names of interrupt and DMA cells.
pub fn problems(doc: &Doc, binding_of: &dyn Fn(&Node) -> Option<Binding>) -> Vec<Problem> {
    let mut out = pins(
        doc,
        &claims(doc, &HashMap::new(), &|_| None, false, Some(false)),
        false,
    );
    out.extend(registers(doc, false));
    let all = nodes(doc);
    let live: Vec<(&[&Node], &Node)> = (all.iter())
        .filter(|(_, okay)| *okay)
        .map(|(c, _)| (c.as_slice(), c[c.len() - 1]))
        .collect();

    // Interrupts by controller and the cells that pick the line.
    let mut irqs = Vec::new();
    for &(chain, n) in &live {
        for (ctrl, line, p, gic) in interrupts(doc, chain, binding_of) {
            let what = match line.as_slice() {
                [0, irq] if gic => format!("SPI {irq}"),
                [1, irq] if gic => format!("PPI {irq}"),
                l => {
                    let l: Vec<String> = l.iter().map(u64::to_string).collect();
                    format!("{} of {}", l.join(" "), who(ctrl))
                }
            };
            irqs.push(((ctrl.path.as_str(), line), (n, p, what)));
        }
    }
    // One driver for both handles a line its instances share, as Zephyr's STM32 ADC driver does
    // for ADC1 and ADC2: the same compatible, or children of one node without their own.
    let driver = |n: &Node| match n.compatibles().next() {
        Some(c) => c.to_string(),
        None => n.path.rsplit_once('/').map_or("", |(p, _)| p).to_string(),
    };
    let irqs = irqs.iter().map(|(k, v)| (k.clone(), v));
    for (a, b) in pairs(irqs, |x| x.0) {
        if driver(a.0) == driver(b.0) || by_design(a.1, b.1) {
            continue;
        }
        out.push(problem(
            Severity::Warning,
            b.0,
            b.1,
            format!("{} shares interrupt {} with {}", who(b.0), b.2, who(a.0)),
            format!(
                "Both take interrupt {}. Zephyr connects one handler to a line unless \
                 CONFIG_SHARED_INTERRUPTS is set and both drivers allow it.",
                b.2
            ),
            format!(
                "check that {} and {} may share it, else move one, at {}",
                who(a.0),
                who(b.0),
                place(b.1.origin.as_ref())
            ),
        ));
    }

    // DMA channels, where the controller's binding names a channel cell.
    let mut dmas = Vec::new();
    for &(_, n) in &live {
        let Some(p) = n.prop("dmas") else { continue };
        for e in binding::specifiers(p, doc, None, &|_| None).unwrap_or_default() {
            let names = binding_of(e.target).and_then(|b| b.cells("dma"));
            let at = names.and_then(|n| n.iter().position(|x| x == "channel"));
            if let Some(ch) = at.and_then(|i| number(e.cells.get(i)?)) {
                dmas.push(((e.target.path.as_str(), ch), (n, p, who(e.target), ch)));
            }
        }
    }
    for (a, b) in pairs(dmas.iter().map(|(k, v)| (*k, v)), |x| x.0) {
        if by_design(a.1, b.1) {
            continue;
        }
        let (ch, dma) = (b.3, b.2);
        out.push(problem(
            Severity::Warning,
            b.0,
            b.1,
            format!(
                "{} uses channel {ch} of {dma}, as {} does",
                who(b.0),
                who(a.0)
            ),
            format!(
                "A DMA channel serves one transfer at a time: the device that starts one first \
                 holds channel {ch} of {dma} and the other's transfer fails."
            ),
            format!(
                "give {} another channel of {dma}, at {}",
                who(b.0),
                place(b.1.origin.as_ref())
            ),
        ));
    }
    out
}

/// Registers two enabled nodes of `doc` both cover, as problems; `linux` reads `doc` as a kernel
/// tree.
pub fn registers(doc: &Doc, linux: bool) -> Vec<Problem> {
    let mut out = Vec::new();
    let all = nodes(doc);
    let live: Vec<(&[&Node], &Node)> = (all.iter())
        .filter(|(_, okay)| *okay)
        .map(|(c, _)| (c.as_slice(), c[c.len() - 1]))
        .collect();
    // Registers of devices in the CPU's address space: every node between the root and the node
    // maps its children's addresses with ranges. A node without a compatible has no driver, such
    // as a bus range or a flash bank. Native boards (`zephyr,posix`) run on the host and their
    // emulated devices have no address space to share.
    type Reg<'a> = (u128, u128, &'a Node, &'a Property);
    let mut regs: Vec<Reg> = Vec::new();
    let native = |chain: &[&Node]| chain[0].compatibles().any(|c| c == "zephyr,posix");
    for &(chain, n) in live.iter().filter(|(chain, _)| !native(chain)) {
        let above = &chain[1..chain.len().saturating_sub(1).max(1)];
        let mapped = above.iter().all(|a| a.prop("ranges").is_some());
        let device = n.prop("compatible").is_some() && chain.len() > 1;
        let Some(p) = n.prop("reg").filter(|_| mapped && device) else {
            continue;
        };
        let Some(r) = binding::regs(p, Some(chain[chain.len() - 2])) else {
            continue;
        };
        for (address, size) in r {
            let start = binding::translate(address, chain);
            if let Some(size) = size.filter(|s| *s > 0) {
                regs.push((start, start.saturating_add(size), n, p));
            }
        }
    }
    regs.sort_by_key(|r| (r.0, r.2.row));
    let mut seen = Vec::new();
    for (i, a) in regs.iter().enumerate() {
        for b in regs[i + 1..].iter().take_while(|b| b.0 < a.1) {
            let (x, y) = later(a, b, |r| r.2);
            // A memory region inside another range is a window onto it or another view of the
            // same memory, as an XSPI controller's mapped PSRAM is.
            let inside = |p: &Reg, q: &Reg| q.0 <= p.0 && p.1 <= q.1;
            let memory = |r: &Reg| {
                r.2.prop("zephyr,memory-region").is_some()
                    || r.2.compatibles().any(|c| c == "mmio-sram")
            };
            let window = (memory(x) || memory(y)) && (inside(x, y) || inside(y, x));
            // A kernel tree names many ranges twice by design: a node's own entries, a block
            // inside a container's range such as a bus's or a system controller's registers,
            // and the nodes a syscon or simple-mfd shares its registers with.
            let mfd = |r: &Reg| (r.2.compatibles()).any(|c| c == "syscon" || c == "simple-mfd");
            let kernel =
                linux && (x.2.path == y.2.path || inside(x, y) || inside(y, x) || mfd(x) || mfd(y));
            let skip = window || kernel || family(x.2, y.2) || by_design(x.3, y.3);
            if skip || seen.contains(&(&x.2.path, &y.2.path)) {
                continue;
            }
            seen.push((&x.2.path, &y.2.path));
            let why = match memory(x) && memory(y) {
                true => "the linker may place both regions' sections in the shared part",
                false => "two drivers on the same registers undo each other's settings",
            };
            out.push(problem(
                Severity::Warning,
                y.2,
                y.3,
                format!("{} overlaps {} at {:#x}", who(y.2), who(x.2), b.0),
                format!(
                    "{} covers {:#x}..{:#x} and {} {:#x}..{:#x}: {why}.",
                    who(x.2),
                    x.0,
                    x.1,
                    who(y.2),
                    y.0,
                    y.1
                ),
                format!(
                    "fix the reg of {} or disable one of the two, at {}",
                    who(y.2),
                    place(y.3.origin.as_ref())
                ),
            ));
        }
    }
    out
}

/// The pins two enabled nodes of `doc` use while they run, among `claims`, as problems; `linux`
/// words them as the kernel settles them.
pub fn pins(doc: &Doc, claims: &[Claim], linux: bool) -> Vec<Problem> {
    let settled = if linux {
        "A pin has one owner at a time: the second request for it fails, -EBUSY for a GPIO."
    } else {
        "A pin carries one function at a time: the driver that sets it up last takes it \
         from the other."
    };
    // A blob or a live tree has no origins: its places go unsaid, as dtc's problems word them.
    let at = |c: &Claim, word: &str| match (&c.prop.origin, linux) {
        (None, true) => String::new(),
        (o, _) => format!("{word}{}", place(o.as_ref())),
    };
    let mut out = Vec::new();
    for (a, b) in conflicts(doc, claims) {
        let pin = &a.pin;
        let (pa, pb) = (at(a, " at "), at(b, " at "));
        let fix = match at(b, ", at ") {
            f if f.is_empty() => ", in the source of the tree".to_string(),
            f => f,
        };
        // Without the kernel's configuration, a line gpiolib-shared.c would share is a doubt.
        let (severity, settled) = match shares(doc, a, b) {
            None => (
                Severity::Warning,
                "A kernel built with CONFIG_GPIO_SHARED shares the line, others refuse the second \
                 request, -EBUSY; this tree comes without the kernel's configuration.",
            ),
            _ => (Severity::Error, settled),
        };
        out.push(problem(
            severity,
            b.node,
            b.prop,
            format!("{pin} is also {}'s pin ({})", a.who(), a.what()),
            format!(
                "{} takes {pin} in {}{pa}, and {} takes it in {}{pb}. {settled}",
                a.who(),
                a.prop.name,
                b.who(),
                b.prop.name,
            ),
            format!(
                "move {} to a free pin or disable one of the two{fix}",
                b.who()
            ),
        ));
    }
    out
}

/// Whether `.dtsi` files set both properties: the SoC's authors placed them so on purpose, as
/// Nordic's CLOCK and POWER share one address, and a board or application cannot change it.
fn by_design(p: &Property, q: &Property) -> bool {
    let dtsi = |p: &Property| {
        (p.origin.as_ref()).is_some_and(|o| o.file.extension().is_some_and(|e| e == "dtsi"))
    };
    dtsi(p) && dtsi(q)
}

/// Pairs of items with the same key whose nodes differ and are not one above the other, the
/// item of the later node second; a node's first item for a key stands for it. Each item pairs
/// only with the first item before it, so a pin that many nodes share gives one pair per node.
fn pairs<'a, K: Hash + Eq, T: Copy>(
    items: impl Iterator<Item = (K, T)>,
    node: impl Fn(T) -> &'a Node,
) -> Vec<(T, T)> {
    let (mut groups, mut at) = (Vec::<Vec<T>>::new(), HashMap::new());
    for (k, t) in items {
        let i = *at.entry(k).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        if !groups[i].iter().any(|&u| std::ptr::eq(node(u), node(t))) {
            groups[i].push(t);
        }
    }
    let mut out = Vec::new();
    for g in groups {
        for (i, &b) in g.iter().enumerate() {
            if let Some(&a) = g[..i].iter().find(|&&a| !family(node(a), node(b))) {
                out.push(later(a, b, &node));
            }
        }
    }
    out
}

/// `a` and `b`, the one whose node comes later in the text second.
fn later<'a, T: Copy>(a: T, b: T, node: impl Fn(T) -> &'a Node) -> (T, T) {
    match node(a).row <= node(b).row {
        true => (a, b),
        false => (b, a),
    }
}

/// Whether the parent of `n` has compatible `c`.
fn parent_is(doc: &Doc, n: &Node, c: &str) -> bool {
    let up = n.path.rsplit_once('/').and_then(|(p, _)| doc.find_path(p));
    up.is_some_and(|p| p.compatibles().any(|x| x == c))
}

/// Whether one node is above the other.
fn family(a: &Node, b: &Node) -> bool {
    let under = |x: &str, y: &str| y == "/" || x.starts_with(&format!("{y}/"));
    under(&a.path, &b.path) || under(&b.path, &a.path)
}

fn problem(
    severity: Severity,
    node: &Node,
    prop: &Property,
    message: String,
    why: String,
    fix: String,
) -> Problem {
    Problem {
        severity,
        kind: Check::Conflict,
        node: node.path.clone(),
        property: Some(prop.name.clone()),
        message,
        why,
        fix,
        at: prop.origin.clone(),
        row: prop.row,
        edit: None,
        chain: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::Index;
    use crate::source::parse;

    fn fixture() -> Doc {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/conflict.dts");
        parse(&std::fs::read_to_string(file).unwrap())
    }

    /// Pins by name in port order, their users with function or property and state; the STM32
    /// ports by address step across the missing C, Nordic ports by their port property.
    #[test]
    fn claims_of_the_fixture() {
        let doc = fixture();
        let functions = HashMap::from([(0, "TX".to_string())]);
        let all = claims(&doc, &functions, &|_| None, false, Some(false));
        let shown: Vec<String> = (all.iter())
            .map(|c| {
                let state = c.state.as_deref().unwrap_or("gpio");
                let on = if c.enabled { "" } else { " off" };
                format!("{} {} {} {state}{on}", c.pin, c.who(), c.what())
            })
            .collect();
        assert_eq!(
            shown,
            [
                "PA5 spi1 SCK default",
                "PA5 button gpios gpio off",
                "PA8 pwm1 CH1 default",
                "PA8 led_blue gpios gpio",
                "PA11 i2c1 SCL default",
                "PA11 i2c1 scl-gpios gpio",
                "PD6 uart4 TX default",
                "PD6 led_red gpios gpio",
                "PD8 uart4 RX default",
                "PG9 spi1 SCK_SLEEP sleep",
                "PG9 led_green gpios gpio",
                "P2.6 uart136 TX default",
                "P2.6 led_p26 gpios gpio",
            ]
        );
        let sleep = all.iter().filter(|c| c.state.as_deref() == Some("sleep"));
        assert!(sleep.clone().count() == 1 && sleep.clone().all(|c| !c.runtime()));
    }

    /// A pin conflict says how Zephyr or the kernel settles it; a kernel tree without origins
    /// names no place.
    #[test]
    fn conflict_wording() {
        let doc = parse(
            r#"/ { gpio: gpio@1 { gpio-controller; #gpio-cells = <2>; };
                leds { compatible = "gpio-leds"; a { gpios = <&gpio 4 0>; };
                    b { gpios = <&gpio 4 0>; }; }; };"#,
        );
        let why = |linux| {
            let found = pins(
                &doc,
                &claims(&doc, &HashMap::new(), &|_| None, linux, Some(false)),
                linux,
            );
            let p = &found[0];
            format!("{} | {}", p.why, p.fix)
        };
        assert_eq!(
            why(false),
            "a takes gpio 4 in gpios at the source, and b takes it in gpios at the source. A pin \
             carries one function at a time: the driver that sets it up last takes it from the \
             other. | move b to a free pin or disable one of the two, at the source"
        );
        assert_eq!(
            why(true),
            "a takes gpio 4 in gpios, and b takes it in gpios. A pin has one owner at a time: the \
             second request for it fails, -EBUSY for a GPIO. | move b to a free pin or disable \
             one of the two, in the source of the tree"
        );
    }

    /// A NEORV32 key and LED on one GPIO number use its input and its output port, a pin shared
    /// on purpose; two LEDs there still conflict.
    #[test]
    fn neorv32_keys_and_leds() {
        let tree = |c: &str| {
            parse(&format!(
                r#"/ {{ soc {{ gpio: gpio@fffc0000 {{ compatible = "{c}"; gpio-controller;
                        #gpio-cells = <2>; }}; }};
                    leds {{ compatible = "gpio-leds"; led0 {{ gpios = <&gpio 0 0>; }}; }};
                    keys {{ compatible = "gpio-keys"; btn0 {{ gpios = <&gpio 0 1>; }}; }};
                    more {{ compatible = "gpio-leds"; led1 {{ gpios = <&gpio 0 0>; }}; }}; }};"#
            ))
        };
        let found = |c| {
            let doc = tree(c);
            let all = claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
            let pairs = shared(&doc, &all);
            pairs
                .iter()
                .map(|(_, b, why)| (b.who().to_string(), why.is_some()))
                .collect::<Vec<_>>()
        };
        let pair = |w: &str, shared| (w.to_string(), shared);
        assert_eq!(
            found("neorv32,gpio"),
            [pair("btn0", true), pair("led1", false)]
        );
        assert_eq!(
            found("vnd,gpio"),
            [pair("btn0", false), pair("led1", false)]
        );
    }

    /// STM32F1 pinmux cells have their own layout: 1128 is PB10 with remap 1.
    #[test]
    fn stm32f1_pins() {
        let doc = parse(
            r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
                pinctrl: pin-controller@40010800 {
                    compatible = "st,stm32f1-pinctrl";
                    #address-cells = <1>; #size-cells = <1>; ranges;
                    gpioa: gpio@40010800 { gpio-controller; reg = <0x40010800 0x400>; };
                    gpiob: gpio@40010c00 { gpio-controller; reg = <0x40010c00 0x400>; };
                    usart3_tx_pb10: usart3_tx_pb10 { pinmux = <1128>; };
                };
                usart3: serial@40004800 {
                    pinctrl-0 = <&usart3_tx_pb10>; pinctrl-names = "default";
                };
            }; };"#,
        );
        let all = claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
        let shown: Vec<String> = (all.iter())
            .map(|c| format!("{} {}", c.pin, c.what()))
            .collect();
        assert_eq!(shown, ["PB10 TX"]);
    }

    /// A GPIO on a connector nexus is the controller pin its `gpio-map` row gives, after
    /// `gpio-map-mask`, through a second nexus too.
    #[test]
    fn gpio_map_nexus() {
        let doc = parse(
            r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
                pin-controller@40010800 {
                    compatible = "st,stm32f1-pinctrl";
                    #address-cells = <1>; #size-cells = <1>; ranges;
                    gpioa: gpio@40010800 { gpio-controller; #gpio-cells = <2>;
                        reg = <0x40010800 0x400>; };
                    gpiob: gpio@40010c00 { gpio-controller; #gpio-cells = <2>;
                        reg = <0x40010c00 0x400>; };
                };
            };
            hdr: connector { #gpio-cells = <2>;
                gpio-map-mask = <0xffffffff 0xffffffc0>;
                gpio-map-pass-thru = <0 0x3f>;
                gpio-map = <12 0 &gpiob 4 0>, <13 0 &gpioa 5 0>; };
            sub: sub { #gpio-cells = <2>; gpio-map = <0 0 &hdr 12 0>; };
            leds { compatible = "gpio-leds";
                l { gpios = <&hdr 13 1>; };
                m { gpios = <&sub 0 0>; }; }; };"#,
        );
        let all = claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
        let shown: Vec<String> = (all.iter())
            .map(|c| format!("{} {}", c.pin, c.who()))
            .collect();
        assert_eq!(shown, ["PA5 l", "PB4 m"]);
    }

    /// `gpio-map-pass-thru` lines up with the parent specifier from the right, as edtlib's
    /// `_pass_thru` does, when the nexus and its parent have different `#gpio-cells`.
    #[test]
    fn gpio_map_pass_thru_right_aligned() {
        let doc = parse(
            r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
                pin-controller@40010800 {
                    compatible = "st,stm32f1-pinctrl";
                    #address-cells = <1>; #size-cells = <1>; ranges;
                    gpioa: gpio@40010800 { gpio-controller; #gpio-cells = <1>;
                        reg = <0x40010800 0x400>; };
                };
            };
            hdr: connector { #gpio-cells = <2>;
                gpio-map-mask = <0xffffffff 0xffffffc0>;
                gpio-map-pass-thru = <0 0x3f>;
                gpio-map = <1 0 &gpioa 0>; };
            leds { compatible = "gpio-leds"; l { gpios = <&hdr 1 7>; }; }; };"#,
        );
        let all = claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
        let shown: Vec<String> = (all.iter())
            .map(|c| format!("{} {}", c.pin, c.who()))
            .collect();
        assert_eq!(shown, ["PA7 l"]);
    }

    /// Registers that two `.dtsi` files share are the SoC's design; a board's node on them is not.
    #[test]
    fn dtsi_overlaps_are_by_design() {
        let tree = |file: &str| {
            parse(&format!(
                "/ {{ soc {{ #address-cells = <1>; #size-cells = <1>; ranges;
                    clock@40000000 {{ compatible = \"a\"; reg = <0x40000000 0x1000>; /* in soc.dtsi:2 */ }};
                    power@40000000 {{ compatible = \"b\"; reg = <0x40000000 0x1000>; /* in {file}:3 */ }};
                }}; }};"
            ))
        };
        let found = |file| problems(&tree(file), &|_| None).len();
        assert_eq!((found("soc_peripherals.dtsi"), found("board.dts")), (0, 1));
    }

    /// A kernel tree's registers that two nodes cover in part; not a node's own entries, a block
    /// inside another's range, nor what a syscon shares.
    #[test]
    fn kernel_register_overlaps() {
        let doc = parse(
            "/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
                gic { compatible = \"g\"; reg = <0x100 0x200>, <0x200 0x100>; };
                bus { compatible = \"b\"; reg = <0x1000 0x1000>; };
                uart { compatible = \"u\"; reg = <0x1100 0x100>; };
                sys { compatible = \"syscon\"; reg = <0x3000 0x100>; };
                rng { compatible = \"r\"; reg = <0x3080 0x100>; };
                spi { compatible = \"s\"; reg = <0x5000 0x100>; };
                i2c { compatible = \"i\"; reg = <0x5080 0x100>; };
            }; };",
        );
        let found: Vec<(String, String)> = (registers(&doc, true).into_iter())
            .map(|p| (p.message, p.fix))
            .collect();
        let fix = "fix the reg of i2c or disable one of the two, at the source";
        assert_eq!(found, [("i2c overlaps spi at 0x5080".into(), fix.into())]);
        assert_eq!(registers(&doc, false).len(), 4);
    }

    /// Nodes that share one key pair each with the first of them, not with every other.
    #[test]
    fn a_shared_key_pairs_each_node_once() {
        let doc = fixture();
        let nodes = ["gpioa", "gpiob", "gpiod"].map(|l| doc.find_label(l).unwrap());
        let found = pairs(nodes.iter().map(|&n| (0, n)), |n| n);
        let names: Vec<_> = found.iter().map(|(a, b)| (who(a), who(b))).collect();
        assert_eq!(names, [("gpioa", "gpiob"), ("gpioa", "gpiod")]);
    }

    /// One problem per conflict, on the later node at its property; sharing that is by design is
    /// left out (see the comments in the fixture).
    #[test]
    fn problems_of_the_fixture() {
        let Some((ws, _)) = crate::big_build("stm32h5f5j_dk-all") else {
            return;
        };
        let index = Index::new(&[ws.join("zephyr/dts/bindings")]);
        let doc = fixture();
        let found = problems(&doc, &|n| binding::node_binding(n, &doc, &|c| index.one(c)));
        let shown: Vec<(Severity, &str, &str, &str)> = (found.iter())
            .map(|p| {
                let prop = p.property.as_deref().unwrap();
                (p.severity, p.node.as_str(), prop, p.message.as_str())
            })
            .collect();
        use Severity::*;
        let spi1 = "/soc/spi@44004000";
        assert_eq!(
            shown,
            [
                (
                    Error,
                    "/leds/led_0",
                    "gpios",
                    "PD6 is also uart4's pin (TX)"
                ),
                (
                    Error,
                    "/leds/led_3",
                    "gpios",
                    "P2.6 is also uart136's pin (pinctrl-0)"
                ),
                (
                    Warning,
                    "/soc/crc@44004200",
                    "reg",
                    "crc overlaps spi1 at 0x44004200"
                ),
                (
                    Warning,
                    spi1,
                    "interrupts",
                    "spi1 shares interrupt SPI 52 with uart4"
                ),
                (
                    Warning,
                    spi1,
                    "dmas",
                    "spi1 uses channel 3 of dma1, as uart4 does"
                ),
            ]
        );
        let (why, fix) = (&found[0].why, &found[0].fix);
        assert!(why.contains("uart4 takes PD6 in pinctrl-0"), "{why}");
        assert!(fix.starts_with("move led_red to a free pin"), "{fix}");
    }

    /// The four big trees claim no register range, interrupt or DMA channel twice (the MP135
    /// findings are in check.rs's real_zephyr_dts), and name pins as their boards do. Only the
    /// RT1170 EVK claims pins twice, as its board files write: lpuart2's flow control in the
    /// revision B overlay takes the 1G Ethernet MDIO pads, the SD card's GPIO pad is ENET_MDC
    /// and the M.2 W_DISABLE pad is LPSPI1's SDI.
    #[test]
    fn big_trees() {
        let rt1170 = [
            "GPIO_AD_31 is also m2_bt_module's pin (w-disable-gpios)",
            "GPIO_AD_32 is also usdhc1's pin (GPIO)",
            "GPIO_DISP_B2_12 is also lpuart2's pin (CTS_B)",
            "GPIO_DISP_B2_12 is also lpuart2's pin (CTS_B)",
            "GPIO_DISP_B2_13 is also lpuart2's pin (RTS_B)",
            "GPIO_DISP_B2_13 is also lpuart2's pin (RTS_B)",
        ];
        for (name, pins, conflicts) in [
            (
                "mimxrt1170_evk-all",
                &["GPIO_AD_04 green_led gpios"][..],
                &rt1170[..],
            ),
            (
                "stm32n6570_dk-all",
                &["PN12 sdmmc2 cd-gpios", "PQ4 gt911 irq-gpios"],
                &[],
            ),
            (
                "stm32h5f5j_dk-all",
                &["PH10 pwm5 CH1", "PH10 red_led_0 gpios"],
                &[],
            ),
            (
                "nrf54h20dk-all",
                &["P2.6 uart136 TX", "P9.2 pwm130 OUT0", "P9.2 led2 gpios"],
                &[],
            ),
        ] {
            let Some((ws, build)) = crate::big_build(name) else {
                continue;
            };
            let b = crate::build::discover(&build).unwrap();
            let index = Index::new(&b.binding_dirs);
            let doc = parse(&std::fs::read_to_string(&b.dts).unwrap());
            let found = problems(&doc, &|n| binding::node_binding(n, &doc, &|c| index.one(c)));
            let messages: Vec<&str> = found.iter().map(|p| p.message.as_str()).collect();
            assert_eq!(messages, conflicts, "{name}");
            let all = claims(
                &doc,
                &pin::nrf_functions(&ws.join("zephyr")),
                &|_| None,
                false,
                Some(false),
            );
            let shown: Vec<String> = (all.iter())
                .filter(|c| c.enabled && c.runtime())
                .map(|c| format!("{} {} {}", c.pin, c.who(), c.what()))
                .collect();
            for p in pins {
                assert!(
                    shown.iter().any(|s| s == p),
                    "{name}: {p} not in {shown:#?}"
                );
            }
        }
    }
}
