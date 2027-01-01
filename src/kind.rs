//! What each node is: a kind word from the folder of its binding under `dts/bindings` (`serial`,
//! `i2c`, `sensor` …), memory regions and partitions by compatible, a family for grouping, the bus
//! the node sits on and the one fact that says most about its kind.

use std::collections::HashMap;
use std::path::Path;

use crate::binding::{self, Binding};
use crate::source::{Doc, Node};

/// Groups of kinds, in the order the Nodes block shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Memory,
    Communication,
    Sensors,
    Timing,
    Gpio,
    System,
    Display,
    /// Bindings in a board's or application's own `dts/bindings`, outside any folder.
    Local,
    Other,
}

impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Family::Memory => "Memory",
            Family::Communication => "Communication",
            Family::Sensors => "Sensors and input",
            Family::Timing => "Timing",
            Family::Gpio => "GPIO and pins",
            Family::System => "System",
            Family::Display => "Display and video",
            Family::Local => "Board-local",
            Family::Other => "Other",
        }
    }
}

/// Kind words by family: binding folders and the words given by compatible, then the kernel's
/// folder names where Zephyr's differ (`leds` for `led`). A word in none is Other.
const FAMILIES: [(Family, &[&str]); 7] = [
    (
        Family::Memory,
        &[
            "memory",
            "partition",
            "mtd",
            "memory-controllers",
            "sram",
            "flash_controller",
            "reserved-memory",
            "retained_mem",
            "nvmem",
            "otp",
            "memory-window",
            "disk",
            "sdhc",
            "retention",
            "mmc",
            "eeprom",
            "fuse",
        ],
    ),
    (
        Family::Communication,
        &[
            "serial",
            "i2c",
            "spi",
            "can",
            "ethernet",
            "usb",
            "usb-c",
            "i2s",
            "i3c",
            "mspi",
            "qspi",
            "ospi",
            "xspi",
            "wifi",
            "bluetooth",
            "ieee802154",
            "lora",
            "modem",
            "w1",
            "espi",
            "smbus",
            "pcie",
            "lin",
            "net",
            "dai",
            "sd",
            "phy",
            "tcpc",
            "peci",
            "hdlc_rcp_if",
            "virtio",
            "audio",
            "hda",
            "dsa",
            "psi5",
            "sent",
            "dali",
            "shi",
            "uaol",
            "alh",
            "pci",
        ],
    ),
    (
        Family::Sensors,
        &[
            "sensor",
            "input",
            "adc",
            "dac",
            "comparator",
            "iio",
            "gnss",
            "fuel-gauge",
            "biometrics",
            "tach",
            "opamp",
            "ps2",
            "battery",
        ],
    ),
    (
        Family::Timing,
        &[
            "timer",
            "counter",
            "pwm",
            "rtc",
            "clock",
            "clock-monitor",
            "watchdog",
            "ptp_clock",
            "timestamp",
        ],
    ),
    (
        Family::Gpio,
        &["gpio", "pinctrl", "led", "led_strip", "mux", "leds"],
    ),
    (
        Family::System,
        &[
            "interrupt-controller",
            "dma",
            "reset",
            "regulator",
            "power",
            "power-domain",
            "cpu",
            "crypto",
            "rng",
            "mfd",
            "syscon",
            "hwinfo",
            "cache",
            "mmu_mpu",
            "arm",
            "riscv",
            "arc",
            "firmware",
            "mbox",
            "ipm",
            "ipc",
            "hwspinlock",
            "crc",
            "edac",
            "debug",
            "bus",
            "charger",
            "cpu_freq",
            "pm_cpu_ops",
            "p_state",
            "wuc",
            "dsp",
            "mhu",
            "mailbox",
            "hwlock",
        ],
    ),
    (
        Family::Display,
        &[
            "display",
            "video",
            "mipi-dbi",
            "mipi-dsi",
            "auxdisplay",
            "sound",
            "buzzer",
            "haptics",
            "media",
        ],
    ),
];

/// Compatibles of the `misc` folder whose family is clear.
const MISC: [(Family, &[&str]); 6] = [
    (Family::Memory, &["st,stm32n6-ramcfg"]),
    (
        Family::Communication,
        &[
            "renesas,ra-sci",
            "renesas,rx-sci",
            "renesas,rx-sci-b",
            "renesas,rz-sci",
            "renesas,rz-sci-b",
            "ti,unicomm",
            "zephyr,modbus-serial",
        ],
    ),
    (
        Family::Timing,
        &[
            "renesas,ra-agt",
            "renesas,ra-ulpt",
            "renesas,rx-mtu",
            "nxp,s32-emios",
            "nxp,imx93-video-pll",
        ],
    ),
    (Family::Gpio, &["intel,timeaware-gpio"]),
    (
        Family::System,
        &[
            "nordic,nrf-ppi",
            "nordic,nrf-ppib",
            "nordic,nrf-dppic",
            "nordic,nrf-dppic-global",
            "nordic,nrf-dppic-local",
            "nordic,nrf-ficr",
            "nordic,nrf-bicr",
            "nordic,nrf-mpc",
            "nordic,ironside-call",
            "renesas,ra-external-interrupt",
            "renesas,rx-external-interrupt",
            "renesas,ra-elc",
            "renesas,rx-dtc",
            "nxp,s32-trgmux",
            "nxp,rt600-dsp-ctrl",
            "nxp,rt700-dsp-ctrl-hifi4",
            "nuvoton,npcx-soc-id",
            "raspberrypi,pico-powman",
            "espressif,esp32-brownout",
            "gd,gd32-syscfg",
            "ene,kb1200-pmu",
            "ene,kb1200-gcfg",
            "st,stm32-npu-cache",
        ],
    ),
    (
        Family::Display,
        &[
            "espressif,esp32-lcd-cam",
            "espressif,esp32-ppa",
            "renesas,ra-drw",
        ],
    ),
];

/// What a node is.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Kind {
    /// The binding folder's name, else `memory`, `partition`, `bus` or `cpu`.
    pub word: String,
    pub family: Family,
    /// The controller the node sits on, as its path, and the node's address there (`0x5d`).
    pub bus: Option<(String, String)>,
    /// Memory size, serial speed, a bus's clock and devices, an expander's pins.
    pub fact: Option<String>,
    /// A memory region's or partition's CPU address and size.
    pub region: Option<(u128, u128)>,
    /// `board` or `app`: whose own binding a board-local node has.
    pub home: Option<&'static str>,
}

/// Every node that has a kind, by path. `folder` names the binding folder of a compatible,
/// `lookup` gives its binding, `app` is the application directory. With `reserved`, as on a
/// kernel tree, a child of `/reserved-memory` with an address is memory.
pub fn kinds(
    doc: &Doc,
    folder: &dyn Fn(&str) -> Option<String>,
    lookup: &dyn Fn(&str) -> Option<Binding>,
    app: Option<&Path>,
    reserved: bool,
) -> HashMap<String, Kind> {
    // The bus a node provides to its children, from its binding's `bus:`.
    let bus = |n: &Node| {
        let b = n.compatibles().find_map(lookup)?;
        b.buses().first().map(|s| s.to_string())
    };
    let home = |c: &str| self::home(&lookup(c)?.path, app);
    let mut out = HashMap::new();
    let mut walk = vec![(doc.nodes.iter().collect::<Vec<_>>(), Vec::new())];
    while let Some((nodes, chain)) = walk.pop() {
        for n in nodes {
            let mut chain: Vec<&Node> = chain.clone();
            chain.push(n);
            if let Some(k) = kind(&chain, folder, &bus, &home, reserved) {
                out.insert(n.path.clone(), k);
            }
            walk.push((n.children.iter().collect(), chain));
        }
    }
    out
}

/// The kind of the last node in `chain` (root first).
fn kind(
    chain: &[&Node],
    folder: &dyn Fn(&str) -> Option<String>,
    bus: &dyn Fn(&Node) -> Option<String>,
    home: &dyn Fn(&str) -> Option<&'static str>,
    reserved: bool,
) -> Option<Kind> {
    let n = chain[chain.len() - 1];
    let parent = chain.len().checked_sub(2).map(|i| chain[i]);
    let has = |n: &Node, c: &str| n.compatibles().any(|x| x == c);
    let device_type = n.prop("device_type").and_then(|p| p.strs().next());
    let provides = bus(n);
    let mut local = None;
    let word = if n.prop("zephyr,memory-region").is_some()
        || has(n, "mmio-sram")
        || device_type == Some("memory")
        || reserved
            && parent.is_some_and(|p| p.path == "/reserved-memory")
            && n.prop("reg").is_some()
    {
        "memory".to_string()
    } else if parent.is_some_and(|p| has(p, "fixed-partitions") || has(p, "fixed-subpartitions")) {
        "partition".into()
    } else if has(n, "simple-bus") {
        "bus".into()
    } else if n.name == "cpus" || device_type == Some("cpu") {
        "cpu".into()
    } else if let Some(w) = n.compatibles().find_map(folder) {
        w
    } else {
        local = Some(n.compatibles().find_map(home)?);
        "board-local".into()
    };
    let of = |table: &[(Family, &[&str])], w: &str| {
        table
            .iter()
            .find(|(_, ws)| ws.contains(&w))
            .map(|(f, _)| *f)
    };
    let family = match word.as_str() {
        _ if local.is_some() => Some(Family::Local),
        "mmc" if n.compatibles().any(|c| c.starts_with("mmc-pwrseq-")) => Some(Family::System),
        "misc" => n.compatibles().find_map(|c| of(&MISC, c)),
        w => of(&FAMILIES, w),
    }
    .unwrap_or(Family::Other);
    let on = parent.filter(|p| bus(p).is_some());
    let unit = n.name.split_once('@').map(|(_, u)| u);
    let bus_at = on
        .zip(unit)
        .map(|(p, u)| (p.path.clone(), format!("0x{u}")));
    let region = matches!(word.as_str(), "memory" | "partition")
        .then(|| {
            let regs = binding::regs(n.prop("reg")?, parent)?;
            let (address, size) = *regs.first()?;
            Some((binding::translate(address, chain), size?))
        })
        .flatten();
    let num = |p| binding::num(n, p);
    let fact = match word.as_str() {
        _ if region.is_some() => region.map(|r| crate::tooling::size(r.1 as u64)),
        "serial" => num("current-speed").map(|s| s.to_string()),
        _ if provides.is_some() => {
            let clock = num("clock-frequency").map(hertz);
            let count = match n.children.len() {
                0 => None,
                1 => Some("1 device".to_string()),
                c => Some(format!("{c} devices")),
            };
            let both: Vec<String> = clock.into_iter().chain(count).collect();
            (!both.is_empty()).then(|| both.join(" · "))
        }
        "gpio" if bus_at.is_some() => num("ngpios").map(|g| format!("{g} pins")),
        _ => None,
    };
    Some(Kind {
        word,
        family,
        bus: bus_at,
        fact,
        region,
        home: local,
    })
}

/// `app` when the binding file sits straight in the application's `dts/bindings`, `board` when
/// in one under a `boards` folder (a board or a shield), else none: Zephyr's own bindings sit in
/// folders.
fn home(binding: &Path, app: Option<&Path>) -> Option<&'static str> {
    let dir = binding.parent().filter(|d| d.ends_with("dts/bindings"))?;
    let root = dir.parent()?.parent()?;
    match () {
        _ if Some(root) == app => Some("app"),
        _ if root.iter().any(|c| c == "boards") => Some("board"),
        _ => None,
    }
}

/// `400 kHz`, `8 MHz`, else hertz.
fn hertz(f: u64) -> String {
    match f {
        f if f >= 1_000_000 && f % 1_000_000 == 0 => format!("{} MHz", f / 1_000_000),
        f if f >= 1000 && f % 1000 == 0 => format!("{} kHz", f / 1000),
        f => format!("{f} Hz"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hertz_reads_as_people_write_it() {
        assert_eq!(hertz(400_000), "400 kHz");
        assert_eq!(hertz(8_000_000), "8 MHz");
        assert_eq!(hertz(32768), "32768 Hz");
    }

    /// A binding straight in a board's or the application's `dts/bindings` makes the node
    /// board-local; one in Zephyr's own, or in a folder, does not.
    #[test]
    fn board_and_app_bindings_are_board_local() {
        let doc = crate::source::parse(
            "/dts-v1/;\n/ { a { compatible = \"x,reset\"; }; b { compatible = \"pwm-servo\"; };\n\
             c { compatible = \"x,top\"; }; d { compatible = \"x,uart\"; }; };",
        );
        let path = |c: &str| match c {
            "x,reset" => "/z/boards/nordic/dk/dts/bindings/x,reset.yaml",
            "pwm-servo" => "/app/dts/bindings/pwm-servo.yaml",
            "x,top" => "/z/dts/bindings/x,top.yaml",
            _ => "/z/dts/bindings/serial/x,uart.yaml",
        };
        let folder = |c: &str| (c == "x,uart").then(|| "serial".to_string());
        let lookup = |c: &str| {
            let mut b = Binding::default();
            b.path = path(c).into();
            Some(b)
        };
        let all = kinds(&doc, &folder, &lookup, Some(Path::new("/app")), false);
        let at = |p: &str| all.get(p).map(|k| (k.word.as_str(), k.family, k.home));
        assert_eq!(
            at("/a"),
            Some(("board-local", Family::Local, Some("board")))
        );
        assert_eq!(at("/b"), Some(("board-local", Family::Local, Some("app"))));
        assert_eq!(at("/c"), None);
        assert_eq!(at("/d"), Some(("serial", Family::Communication, None)));
    }

    /// The MP135 build's nodes by kind: memory by compatible, devices by binding folder, the
    /// bus each I2C device sits on and the facts.
    #[test]
    fn kinds_of_the_mp135_build() {
        let Some((ws, build)) = crate::build_in("zephyr/build") else {
            return;
        };
        let text = std::fs::read_to_string(build.join("zephyr/zephyr.dts")).unwrap();
        let dirs = vec![ws.join("zephyr/dts/bindings")];
        let index = binding::Index::new(&dirs);
        let doc = crate::source::parse(&text);
        let all = kinds(&doc, &|c| index.folder(c), &|c| index.one(c), None, false);
        let at = |label: &str| {
            let k = &all[&doc.find_label(label).unwrap().path];
            let bus = k.bus.as_ref().map(|(p, a)| format!("{p} {a}"));
            (k.word.as_str(), k.family, k.fact.as_deref(), bus)
        };
        assert_eq!(
            at("sysram"),
            ("memory", Family::Memory, Some("112 KiB"), None)
        );
        assert_eq!(
            at("uart4"),
            ("serial", Family::Communication, Some("115200"), None)
        );
        assert_eq!(at("i2c4").2, Some("100 kHz · 1 device"));
        let gt911 = at("gt911");
        assert_eq!((gt911.0, gt911.1), ("input", Family::Sensors));
        assert_eq!(gt911.3.as_deref(), Some("/soc/i2c@4c006000 0x5d"));
        assert_eq!(at("mcp23017").2, Some("16 pins"));
        assert_eq!(at("pmic").0, "regulator");
        assert_eq!(at("mipid02").1, Family::Display);
        assert_eq!(all["/soc"].word, "bus");
        assert_eq!(all["/cpus"].word, "cpu");
        assert!(!all.contains_key("/") && !all.contains_key("/chosen"));
        let eth = all[&doc.find_label("eth_ram").unwrap().path].region;
        assert_eq!(eth, Some((0x2fff8000, 0x8000)));
    }

    #[test]
    fn mmc_pwrseq_is_system() {
        let doc =
            crate::source::parse("/ { wifi-pwrseq { compatible = \"mmc-pwrseq-simple\"; }; };");
        let got = kinds(&doc, &|_| Some("mmc".into()), &|_| None, None, false);
        let k = &got["/wifi-pwrseq"];
        assert_eq!((k.word.as_str(), k.family), ("mmc", Family::System));
    }
}
