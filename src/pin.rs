//! Pins as their vendors name them: the lines of a tree's GPIO controllers and the pins its
//! pinctrl configurations set, each vendor's cells read as Zephyr's headers lay them out.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::binding;
use crate::source::{Cell, Doc, Node, Property};

/// A GPIO port as its vendor names it; ports sort by name and then by number.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Port {
    /// A port by letter after a prefix: PA5 on STM32, PTA5 on Kinetis.
    Letter(&'static str, u64),
    /// A port by number between a prefix and a separator: P0.5 on Nordic, P0_5 on MCX.
    Number(&'static str, u64, char),
    /// One row of pins after a prefix, whatever GPIO controller holds them: GPIO43 on ESP32.
    Flat(&'static str, u32, usize),
    /// A port by hex digit and a pin by two digits: P411 and PB01 on Renesas RA.
    Hex(u64),
    /// A pad with a name of its own, i.MX GPIO_AD_B0_12; its pin is the pad's mux register.
    Pad(String),
    /// Another GPIO controller: its row in the text, for the order, and its label.
    Other(usize, String),
    /// A pin or pin group of a kernel tree by the kernel's name for it, under the pin controller
    /// at that row of the text; its pin is 0.
    Name(usize, Natural),
}

/// A name whose runs of digits sort by number: gpio2 before gpio10.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Natural(pub String);

impl Ord for Natural {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        fn runs(mut s: &str) -> Vec<(bool, u64, &str)> {
            let mut out = Vec::new();
            while let Some(c) = s.chars().next() {
                let digit = c.is_ascii_digit();
                let end = s.find(|x: char| x.is_ascii_digit() != digit);
                let (run, rest) = s.split_at(end.unwrap_or(s.len()));
                out.push(match digit {
                    true => (false, run.parse().unwrap_or(u64::MAX), ""),
                    false => (true, 0, run),
                });
                s = rest;
            }
            out
        }
        (runs(&self.0).cmp(&runs(&other.0))).then_with(|| self.0.cmp(&other.0))
    }
}

impl PartialOrd for Natural {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pin {
    pub port: Port,
    pub pin: u64,
}

/// As people say it: PD6, P2.6, gpio1 5.
impl fmt::Display for Pin {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.port {
            Port::Letter(pre, p @ 0..26) => {
                write!(f, "{pre}{}{}", char::from(b'A' + *p as u8), self.pin)
            }
            Port::Letter(pre, p) => write!(f, "{pre}{p}.{}", self.pin),
            Port::Number(pre, p, sep) => write!(f, "{pre}{p}{sep}{}", self.pin),
            Port::Flat(pre, 8, w) => write!(f, "{pre}{:0w$o}", self.pin),
            Port::Flat(pre, 16, w) => write!(f, "{pre}{:0w$X}", self.pin),
            Port::Flat(pre, _, w) => write!(f, "{pre}{:0w$}", self.pin),
            Port::Hex(p) => write!(f, "P{p:X}{:02}", self.pin),
            Port::Pad(name) => f.write_str(name),
            Port::Other(_, c) => write!(f, "{c} {}", self.pin),
            Port::Name(_, n) => f.write_str(&n.0),
        }
    }
}

/// How a pin controller's cells (`pinmux`, `pins` or `psels`) give a pin, as the header that
/// writes them lays them out. `cargo test pinmaps` checks that each header still says so.
struct Layout {
    /// The compatible of the node above the pinctrl configurations.
    ctl: &'static str,
    /// The port field and the pin field of a cell: shift and mask.
    port: (u32, u64),
    pin: (u32, u64),
    /// A cell that names no pin, such as an analog bus route.
    skip: fn(u64) -> bool,
    /// The pin by the vendor's names for port `port` and pin `pin`; `None` where the tree
    /// numbers pins otherwise.
    name: fn(&Map, u64, u64) -> Option<Pin>,
    /// Where names spell the pin: `Node` for configuration node names such as uart4_tx_pd6,
    /// `Last` for macros such as UART0_TX_PTB17, `First` for macros such as PB3A_CAN0_RX.
    spelled: Spelled,
    /// The header, relative to the west workspace (to the kernel source for [`KERNEL`] rows), and
    /// lines of it that hold the fields above.
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the pinmaps test"))]
    header: &'static str,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the pinmaps test"))]
    says: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq)]
enum Spelled {
    Node,
    NodeFirst,
    Last,
    First,
    /// The cell's mode names the function: AF8, GPIO, ANALOG (see [`stm32_mode`]).
    Mode,
}

const NO: fn(u64) -> bool = |_| false;

/// The pin layouts by pin controller. Nordic cells name the function too (see
/// [`nrf_functions`]); i.MX cells point at pad nodes instead (see [`iomuxc`]).
const LAYOUTS: &[Layout] = &[
    Layout {
        ctl: "nordic,nrf-pinctrl",
        port: (5, 0xf),
        pin: (0, 0x1f),
        // NRF_PIN_DISCONNECTED: the pin field all ones.
        skip: |v| v & 0x1ff == 0x1ff,
        name: |_, p, n| Some(at(Port::Number("P", p, '.'), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/nrf-pinctrl.h",
        says: &[
            "#define NRF_PIN_POS 0U",
            "#define NRF_PIN_MSK 0x1FFU",
            "((((((port) * 32U) + (pin)) & NRF_PIN_MSK) << NRF_PIN_POS) |",
            "#define NRF_FUN_POS 24U",
            "#define NRF_FUN_MSK 0xFFU",
            "#define NRF_PIN_DISCONNECTED NRF_PIN_MSK",
        ],
    },
    Layout {
        ctl: "st,stm32-pinctrl",
        port: (9, 0x1f),
        pin: (5, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/stm32-pinctrl.h",
        says: &[
            "#define STM32_LINE_SHIFT 5U",
            "#define STM32_LINE_MASK 0xFU",
            "#define STM32_PORT_SHIFT 9U",
            "#define STM32_PORT_MASK 0x1FU",
        ],
    },
    Layout {
        ctl: "st,stm32f1-pinctrl",
        port: (6, 0xf),
        pin: (2, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/stm32f1-pinctrl.h",
        says: &[
            "#define STM32_LINE_SHIFT 2U",
            "#define STM32_LINE_MASK 0xFU",
            "#define STM32_PORT_SHIFT 6U",
            "#define STM32_PORT_MASK 0xFU",
        ],
    },
    // KINETIS_MUX, and the MCX headers' macros like it. Ports go by letter on Kinetis (PTA5)
    // and by number on MCX (P0_5).
    Layout {
        ctl: "nxp,port-pinctrl",
        port: (28, 0xf),
        pin: (22, 0x3f),
        skip: NO,
        name: |m, p, n| Some(at(kinetis(m.mcx, p), n)),
        spelled: Spelled::Last,
        header: "modules/hal/nxp/dts/nxp/kinetis/k32lx/pinctrl/K32L3A60VPJ1A-pinctrl.h",
        says: &["(((((port) - 'A') & 0xF) << 28) | (((pin) & 0x3F) << 22) |"],
    },
    // IOCON_MUX: the register offset in bits 20 to 31, which is port * 32 + pin where the GPIO
    // ports are LPC ones. The LPC11U6x offsets follow the IOCON register map
    // (lpc11u6x-pinctrl.h), and the RT7xx IOPCTL instance in bits 15 to 17 starts ports that
    // its header names only in comments, so neither is read.
    Layout {
        ctl: "nxp,lpc-iocon-pinctrl",
        port: (25, 0x7f),
        pin: (20, 0x1f),
        skip: |v| (v >> 15) & 7 != 0,
        name: |m, p, n| m.lpc.then(|| at(Port::Number("PIO", p, '_'), n)),
        spelled: Spelled::Last,
        header: "modules/hal/nxp/dts/nxp/lpc/lpc55xxx/pinctrl/LPC55S69JBD100-pinctrl.h",
        says: &["(((offset & 0xFFF) << 20) |"],
    },
    // IOPCTL_MUX: as IOCON_MUX, with the RT7xx instance.
    Layout {
        ctl: "nxp,rt-iocon-pinctrl",
        port: (25, 0x7f),
        pin: (20, 0x1f),
        skip: |v| (v >> 15) & 7 != 0,
        name: |m, p, n| m.lpc.then(|| at(Port::Number("PIO", p, '_'), n)),
        spelled: Spelled::Last,
        header: "modules/hal/nxp/dts/nxp/imxrt/imxrt7xx/pinctrl/MIMXRT798SGFOB-pinctrl.h",
        says: &["((((index) & 0x7) << 15) |", "(((offset) & 0xFFF) << 20) |"],
    },
    Layout {
        ctl: "atmel,sam-pinctrl",
        port: (0, 0xf),
        pin: (4, 0x1f),
        skip: NO,
        name: pa,
        spelled: Spelled::First,
        header: "modules/hal/atmel/include/dt-bindings/pinctrl/atmel_sam_pinctrl.h",
        says: &[
            "#define SAM_PINMUX_PORT_MSK (0xFU)",
            "#define SAM_PINMUX_PORT_POS (0U)",
            "#define SAM_PINMUX_PIN_MSK (0x1FU)",
            "#define SAM_PINMUX_PIN_POS (SAM_PINMUX_PORT_POS + 4U)",
        ],
    },
    Layout {
        ctl: "infineon,pinctrl",
        port: (0, 0xff),
        pin: (8, 0xff),
        skip: NO,
        name: |_, p, n| Some(at(Port::Number("P", p, '.'), n)),
        spelled: Spelled::NodeFirst,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ifx_cat1-pinctrl.h",
        says: &[
            "#define SOC_PINMUX_PORT_POS (0)",
            "#define SOC_PINMUX_PORT_MASK (0xFFul << SOC_PINMUX_PORT_POS)",
            "#define SOC_PINMUX_PIN_POS (8)",
            "#define SOC_PINMUX_PIN_MASK (0xFFul << SOC_PINMUX_PIN_POS)",
        ],
    },
    Layout {
        ctl: "silabs,dbus-pinctrl",
        port: (0, 0xf),
        pin: (4, 0xf),
        // SILABS_ABUS routes an analog bus.
        skip: |v| v >> 31 == 1,
        name: pa,
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/silabs-pinctrl-dbus.h",
        says: &[
            "#define SILABS_PINCTRL_GPIO_PORT_MASK 0x0000000FUL",
            "#define SILABS_PINCTRL_GPIO_PIN_MASK 0x000000F0UL",
            "#define SILABS_PINCTRL_ANALOG_MASK 0x80000000UL",
        ],
    },
    Layout {
        ctl: "espressif,esp32-pinctrl",
        port: (0, 0),
        pin: (0, 0x3f),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/esp-pinctrl-common.h",
        says: &[
            "#define ESP32_PIN_NUM_SHIFT 0U",
            "#define ESP32_PIN_NUM_MASK 0x3FU",
        ],
    },
    Layout {
        ctl: "atmel,sam0-pinctrl",
        port: (0, 0xf),
        pin: (4, 0x1f),
        skip: NO,
        name: pa,
        spelled: Spelled::First,
        header: "modules/hal/atmel/include/dt-bindings/pinctrl/atmel_sam_pinctrl.h",
        says: &[
            "#define SAM_PINMUX_PORT_MSK (0xFU)",
            "#define SAM_PINMUX_PORT_POS (0U)",
            "#define SAM_PINMUX_PIN_MSK (0x1FU)",
            "#define SAM_PINMUX_PIN_POS (SAM_PINMUX_PORT_POS + 4U)",
        ],
    },
    Layout {
        ctl: "microchip,port-g1-pinctrl",
        port: (0, 0xf),
        pin: (4, 0x1f),
        skip: NO,
        name: pa,
        spelled: Spelled::First,
        header: "modules/hal/microchip/include/dt-bindings/pic32c/pic32cx_sg/common/mchp_pinctrl_pinmux_pic32c.h",
        says: &[
            "#define MCHP_PINMUX_PORT_MSK (0xFU)",
            "#define MCHP_PINMUX_PORT_POS (0U)",
            "#define MCHP_PINMUX_PIN_MSK (0x1FU)",
            "#define MCHP_PINMUX_PIN_POS (MCHP_PINMUX_PORT_POS + 4U)",
        ],
    },
    // Microchip MEC names a pin by its GPIO number in octal: GPIO004, GPIO040.
    Layout {
        ctl: "microchip,xec-pinctrl",
        port: (0, 0xf),
        pin: (4, 0x1f),
        skip: NO,
        name: |_, p, n| Some(at(Port::Flat("GPIO", 8, 3), p * 32 + n)),
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/mchp-xec-pinctrl.h",
        says: &[
            "#define MCHP_XEC_PINMUX_PORT_POS 0",
            "#define MCHP_XEC_PINMUX_PORT_MSK 0xf",
            "#define MCHP_XEC_PINMUX_PIN_POS 4",
            "#define MCHP_XEC_PINMUX_PIN_MSK 0x1f",
        ],
    },
    Layout {
        ctl: "gd,gd32-pinctrl-af",
        port: (0, 0xf),
        pin: (4, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::Last,
        header: "modules/hal/gigadevice/include/dt-bindings/pinctrl/gd32-af.h",
        says: &[
            "#define GD32_PORT_MSK 0xFU",
            "#define GD32_PORT_POS 0U",
            "#define GD32_PIN_MSK 0xFU",
            "#define GD32_PIN_POS 4U",
        ],
    },
    Layout {
        ctl: "gd,gd32-pinctrl-afio",
        port: (0, 0xf),
        pin: (4, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::Last,
        header: "modules/hal/gigadevice/include/dt-bindings/pinctrl/gd32-afio.h",
        says: &[
            "#define GD32_PORT_MSK 0xFU",
            "#define GD32_PORT_POS 0U",
            "#define GD32_PIN_MSK 0xFU",
            "#define GD32_PIN_POS 4U",
        ],
    },
    Layout {
        ctl: "openisa,rv32m1-pinctrl",
        port: (28, 0xf),
        pin: (22, 0x3f),
        skip: NO,
        name: |_, p, n| Some(at(Port::Letter("PT", p), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/rv32m1-pinctrl.h",
        says: &["(((((port) - 'A') & 0xF) << 28) | (((pin) & 0x3F) << 22) |"],
    },
    // NVT_PINMUX, PA0MFP_UART0_RXD. The pin field is four bits (PIN_INDEX in
    // soc/nuvoton/numaker/common/pinctrl_soc.h).
    Layout {
        ctl: "nuvoton,numaker-pinctrl",
        port: (28, 0xf),
        pin: (24, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::First,
        header: "modules/hal/nuvoton/dts/pinctrl/m2l31ki-pinctrl.h",
        says: &["((((port) - 'A') << 28) | ((pinIndex) << 24) |"],
    },
    Layout {
        ctl: "infineon,xmc4xxx-pinctrl",
        port: (0, 0xf),
        pin: (4, 0xf),
        skip: NO,
        name: |_, p, n| Some(at(Port::Number("P", p, '.'), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/xmc4xxx-pinctrl.h",
        says: &[
            "#define XMC4XXX_PORT_POS 0",
            "#define XMC4XXX_PORT_MASK 0xf",
            "#define XMC4XXX_PIN_POS 4",
            "#define XMC4XXX_PIN_MASK 0xf",
        ],
    },
    Layout {
        ctl: "adi,max32-pinctrl",
        port: (4, 0xf),
        pin: (8, 0xff),
        skip: NO,
        name: |_, p, n| Some(at(Port::Number("P", p, '.'), n)),
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/max32-pinctrl.h",
        says: &[
            "#define MAX32_PORT_SHIFT 4U",
            "#define MAX32_PORT_MASK 0x0FU",
            "#define MAX32_PIN_SHIFT 8U",
            "#define MAX32_PIN_MASK 0xFFU",
        ],
    },
    Layout {
        ctl: "raspberrypi,pico-pinctrl",
        port: (0, 0),
        pin: (5, 0x3f),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/rpi-pico-pinctrl-common.h",
        says: &["#define RP2_PIN_NUM_POS 5", "#define RP2_PIN_NUM_MASK 0x3f"],
    },
    // ENE_KB1200_PINMUX(n): GPIO n in hex, GPIO4E, its bank in bits 5 to 7.
    Layout {
        ctl: "ene,kb1200-pinctrl",
        port: (5, 0x7),
        pin: (0, 0x1f),
        skip: NO,
        name: |_, p, n| Some(at(Port::Flat("GPIO", 16, 2), p * 32 + n)),
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ene-kb1200-pinctrl.h",
        says: &[
            "#define ENE_KB1200_PINMUX_PORT_POS 5",
            "#define ENE_KB1200_PINMUX_PORT_MSK 0x7",
            "#define ENE_KB1200_PINMUX_PIN_POS 0",
            "#define ENE_KB1200_PINMUX_PIN_MSK 0x1f",
        ],
    },
    // REALTEK_RTS5912_PINMUX(n): GPIO n, GPIO052, split at bit 5.
    Layout {
        ctl: "realtek,rts5912-pinctrl",
        port: (18, 0x3f),
        pin: (3, 0x1f),
        skip: NO,
        name: |_, p, n| Some(at(Port::Flat("GPIO", 10, 3), p * 32 + n)),
        spelled: Spelled::Node,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/realtek-rts5912-pinctrl.h",
        says: &[
            "#define REALTEK_RTS5912_GPIO_HIGH_POS 18",
            "#define REALTEK_RTS5912_GPIO_HIGH_MSK 0x3f",
            "#define REALTEK_RTS5912_GPIO_LOW_POS 3",
            "#define REALTEK_RTS5912_GPIO_LOW_MSK 0x1f",
        ],
    },
    Layout {
        ctl: "ambiq,apollo3-pinctrl",
        port: (0, 0),
        pin: (4, 0x7f),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ambiq-apollo3-pinctrl.h",
        says: &[
            "#define APOLLO3_PIN_NUM_POS 4",
            "#define APOLLO3_PIN_NUM_MASK 0x7f",
        ],
    },
    Layout {
        ctl: "ambiq,apollo4-pinctrl",
        port: (0, 0),
        pin: (4, 0x7f),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ambiq-apollo4-pinctrl.h",
        says: &[
            "#define APOLLO4_PIN_NUM_POS 4",
            "#define APOLLO4_PIN_NUM_MASK 0x7f",
        ],
    },
    Layout {
        ctl: "ambiq,apollo5-pinctrl",
        port: (0, 0),
        pin: (4, 0xff),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ambiq-apollo5-pinctrl.h",
        says: &[
            "#define APOLLO5_PIN_NUM_POS 4",
            "#define APOLLO5_PIN_NUM_MASK 0xff",
        ],
    },
    Layout {
        ctl: "brcm,bcm2711-pinctrl",
        port: (0, 0),
        pin: (0, 0xff),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("GPIO", 10, 0), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/bcm2711-pinctrl.h",
        says: &["(((pin) & 0xFF) | (((func) & 0x7) << 8))"],
    },
    // RA_PSEL, in `psels`: P411 is port 4, pin 11.
    Layout {
        ctl: "renesas,ra-pinctrl-pfs",
        port: (0, 0xf),
        pin: (4, 0xf),
        skip: NO,
        name: |_, p, n| Some(at(Port::Hex(p), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/renesas/pinctrl-ra.h",
        says: &[
            "#define RA_PORT_NUM_POS 0",
            "#define RA_PORT_NUM_MASK 0xf",
            "#define RA_PIN_NUM_POS 4",
            "#define RA_PIN_NUM_MASK 0xf",
        ],
    },
    // Alif pins go by port and pin, P1_2; its GPIO ports are DesignWare controllers that the
    // tree does not number, so their lines keep the controller's name.
    Layout {
        ctl: "alif,pinctrl",
        port: (6, 0x1f),
        pin: (3, 0x7),
        skip: NO,
        name: |_, p, n| Some(at(Port::Number("P", p, '_'), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/alif-ensemble-pinctrl.h",
        says: &[
            "#define ALIF_PINMUX_PIN_POS 3U",
            "#define ALIF_PINMUX_PIN_MASK 0x7U",
            "#define ALIF_PINMUX_PORT_POS 6U",
            "#define ALIF_PINMUX_PORT_MASK 0x1FU",
        ],
    },
    // CC32xx cells name the package pin, PIN_55, which the GPIO ports reach through a table
    // of the SoC's, so their lines keep the controller's name.
    Layout {
        ctl: "ti,cc32xx-pinctrl",
        port: (0, 0),
        pin: (16, 0x3f),
        skip: NO,
        name: |_, _, n| Some(at(Port::Flat("PIN_", 10, 2), n)),
        spelled: Spelled::Last,
        header: "zephyr/include/zephyr/dt-bindings/pinctrl/ti-cc32xx-pinctrl.h",
        says: &[
            "#define TI_CC32XX_PIN_MSK 0x3FU",
            "#define TI_CC32XX_PIN_POS 16U",
        ],
    },
];

/// The STM32 pin controllers of the kernel, by the compatibles pinctrl-stm32 matches; read on
/// kernel trees only, where [`LAYOUTS`] is not.
const KERNEL: &[Layout] = &[
    stm32("st,stm32f429-pinctrl"),
    stm32("st,stm32f469-pinctrl"),
    stm32("st,stm32f746-pinctrl"),
    stm32("st,stm32f769-pinctrl"),
    stm32("st,stm32h743-pinctrl"),
    stm32("st,stm32mp135-pinctrl"),
    stm32("st,stm32mp157-pinctrl"),
    stm32("st,stm32mp157-z-pinctrl"),
    stm32("st,stm32mp257-pinctrl"),
    stm32("st,stm32mp257-z-pinctrl"),
];

/// The kernel's STM32_PINMUX, unlike Zephyr's: PIN_NO(port, line), port * 16 + line, above an
/// eight bit mode.
const fn stm32(ctl: &'static str) -> Layout {
    Layout {
        ctl,
        port: (12, 0xff),
        pin: (8, 0xf),
        skip: NO,
        name: pa,
        spelled: Spelled::Mode,
        header: "include/dt-bindings/pinctrl/stm32-pinfunc.h",
        says: &[
            "#define GPIO 0x0",
            "#define AF0 0x1",
            "#define AF15 0x10",
            "#define ANALOG 0x11",
            "#define RSVD 0x12",
            "#define PIN_NO(port, line) (((port) - 'A') * 0x10 + (line))",
            "#define STM32_PINMUX(port, line, mode) (((PIN_NO(port, line)) << 8) | (mode))",
        ],
    }
}

/// The mode of a kernel STM32 cell as stm32-pinfunc.h names it.
fn stm32_mode(v: u64) -> Option<String> {
    Some(match v & 0xff {
        0 => GPIO.into(),
        m @ 1..=0x10 => format!("AF{}", m - 1),
        0x11 => "ANALOG".into(),
        0x12 => "RSVD".into(),
        _ => return None,
    })
}

/// The port of a kernel STM32 GPIO bank as pinctrl-stm32.c finds it: the first pin of its
/// first `gpio-ranges` entry over 16, else its `st,bank-name`, GPIOA. Its line N is pin N.
fn stm32_bank(n: &Node) -> Option<(Port, u64)> {
    let ranges = n
        .prop("gpio-ranges")
        .map(|p| binding::cells(p).collect::<Vec<_>>());
    let first = ranges.and_then(|c| number(c.get(2)?)).map(|pin| pin / 16);
    let named = || match n
        .prop("st,bank-name")?
        .strs()
        .next()?
        .strip_prefix("GPIO")?
    {
        b if b.len() == 1 && b.as_bytes()[0].is_ascii_uppercase() => {
            Some(u64::from(b.as_bytes()[0] - b'A'))
        }
        _ => None,
    };
    Some((Port::Letter("P", first.or_else(named)?), 0))
}

/// The pin controllers that a kernel tree's default pinctrl states select configurations of and
/// no kernel rule reads, once each in tree order: each configuration's nearest node above with a
/// compatible.
pub fn undecoded(doc: &Doc) -> Vec<&Node> {
    let mut out: Vec<&Node> = Vec::new();
    fn default(n: &Node) -> Option<&Property> {
        let i = n
            .prop("pinctrl-names")?
            .strs()
            .position(|s| s == "default")?;
        n.prop(&format!("pinctrl-{i}"))
    }
    let states = doc.walk().filter_map(default);
    for config in states
        .flat_map(Property::refs)
        .filter_map(|r| binding::target(doc, r))
    {
        let Some(ctl) = controller(doc, config) else {
            continue;
        };
        let read = ctl.compatibles().any(|c| KERNEL.iter().any(|l| l.ctl == c))
            || kernel_pins(ctl, config).is_some();
        if !read && !out.iter().any(|n| n.path == ctl.path) {
            out.push(ctl);
        }
    }
    out
}

/// The pin controller of kernel pinctrl configuration `config`: its nearest node above with a
/// compatible.
fn controller<'d>(doc: &'d Doc, config: &Node) -> Option<&'d Node> {
    let mut at = config.path.as_str();
    loop {
        let (up, _) = at.rsplit_once('/').filter(|(up, _)| !up.is_empty())?;
        match doc.find_path(up) {
            Some(n) if n.prop("compatible").is_some() => return Some(n),
            _ => at = up,
        }
    }
}

/// The vendor prefixes of the string properties that name pins or groups and their function, as
/// pinconf-generic.c reads `pins`, `groups` and `function` (pinconf_generic_dt_subnode_to_map)
/// and tegra, mvebu, spear and sunxi read their own (tegra_pinctrl_dt_subnode_to_map,
/// mvebu_pinctrl_dt_node_to_map, spear_pinctrl_dt_node_to_map, sunxi_pctrl_dt_node_to_map).
const PREFIXES: &[&str] = &["", "nvidia,", "marvell,", "st,", "allwinner,"];

/// The pins and groups kernel pinctrl configuration `config` of pin controller `ctl` muxes, by
/// the kernel's names, with their functions; `None` when no rule reads the configuration. A node
/// of it that names pins or groups with no function only sets them up, so it claims nothing.
fn kernel_pins(ctl: &Node, config: &Node) -> Option<Vec<(Pin, Option<String>)>> {
    let name = |n: &str| Pin {
        port: Port::Name(ctl.row, Natural(n.into())),
        pin: 0,
    };
    let (mut out, mut read) = (Vec::new(), false);
    for group in std::iter::once(config).chain(&config.children) {
        let cells = |p: &str| {
            let cells = group.prop(p).map(|p| binding::cells(p).map(number));
            cells.map(|c| c.collect::<Vec<_>>())
        };
        // rockchip,pins = <bank pin mux &config> (rockchip_pinctrl_parse_groups): pin `pin` of
        // bank `bank`, named gpio<bank>-<pin>, its function the node above the configuration
        // (rockchip_pinctrl_parse_functions), mux 0 its GPIO (RK_FUNC_GPIO, rockchip.h).
        if let Some(c) = cells("rockchip,pins") {
            read = true;
            let above = config.path.rsplit('/').nth(1).unwrap_or_default();
            let above = above.split('@').next().unwrap_or_default();
            for c in c.chunks(4) {
                let [Some(bank), Some(pin), Some(mux), ..] = *c else {
                    continue;
                };
                let function = if mux == 0 { GPIO } else { above };
                out.push((name(&format!("gpio{bank}-{pin}")), Some(function.into())));
            }
        }
        // brcm,pins = <14 15> with one brcm,function or one per pin, of the configuration node
        // itself (bcm2835_pctl_dt_node_to_map): pin gpioN (BCM2835_GPIO_PIN), muxed to the
        // function bcm2835_functions names, BCM2835_FSEL_GPIO_IN and _OUT (bcm2835.h) its GPIO.
        let bcm = std::ptr::eq(group, config) && kernel_vendor(ctl) == Some("bcm2835");
        if let Some(pins) = cells("brcm,pins").filter(|_| bcm) {
            read = true;
            let fsel = [
                "gpio_in", "gpio_out", "alt5", "alt4", "alt0", "alt1", "alt2", "alt3",
            ];
            let f = cells("brcm,function").unwrap_or_default();
            for (i, pin) in pins.iter().enumerate() {
                let f = f.get(if f.len() > 1 { i } else { 0 }).copied().flatten();
                let (Some(pin), Some(f)) = (pin, f.and_then(|f| fsel.get(f as usize))) else {
                    continue;
                };
                let function = if f.starts_with("gpio") { GPIO } else { f };
                out.push((name(&format!("gpio{pin}")), Some(function.into())));
            }
        }
        // atmel,pins = <bank pin mux config> (at91_pinctrl_parse_groups): pin pio<bank><pin>, its
        // bank by letter (at91_pinctrl_probe), its function the node above the configuration
        // (at91_pinctrl_parse_functions), mux 0 its GPIO (AT91_PERIPH_GPIO, at91.h).
        if let Some(c) = cells("atmel,pins") {
            read = true;
            let above = config.path.rsplit('/').nth(1).unwrap_or_default();
            let above = above.split('@').next().unwrap_or_default();
            for c in c.chunks(4) {
                let [Some(bank @ 0..26), Some(pin), Some(mux), ..] = *c else {
                    continue;
                };
                let function = if mux == 0 { GPIO } else { above };
                let pin = format!("pio{}{pin}", char::from(b'A' + bank as u8));
                out.push((name(&pin), Some(function.into())));
            }
        }
        // A PIO4 cell (atmel_pctl_xlate_pinfunc): pin number in bits 0 to 7, P<bank><line> with
        // 32 lines a bank (atmel_pinctrl_probe), function in bits 16 to 19 by atmel_functions.
        let pio4 = kernel_vendor(ctl) == Some("pio4");
        if let Some(c) = cells("pinmux").filter(|_| pio4) {
            read = true;
            let functions = ["GPIO", "A", "B", "C", "D", "E", "F", "G"];
            for v in c.into_iter().flatten() {
                let (pin, f) = (v & 0xff, (v >> 16) & 0xf);
                let pin = format!("P{}{}", char::from(b'A' + (pin / 32) as u8), pin % 32);
                let f = functions.get(f as usize).map(|f| f.to_string());
                out.push((name(&pin), f));
            }
        }
        // pinctrl-single,pins = <offset value>, with a mux cell more for #pinctrl-cells = <2>,
        // or pinctrl-single,bits = <offset value mask> with pinctrl-single,bit-per-mux, of the
        // configuration node itself (pcs_dt_node_to_map): the pin at the offset counts registers
        // of pinctrl-single,register-width bits, or fields as wide as the function mask
        // (pcs_get_pin_by_offset), each field of the mask a pin more
        // (pcs_parse_bits_in_pinctrl_entry), named PIN<number> (core.c), its function the node.
        let pcs = std::ptr::eq(group, config) && kernel_vendor(ctl) == Some("pcs");
        let num = |p: &str| binding::num(ctl, p);
        if let (true, Some(width)) = (pcs, num("pinctrl-single,register-width")) {
            let bits = ctl.prop("pinctrl-single,bit-per-mux").is_some();
            let fmask = num("pinctrl-single,function-mask").unwrap_or(0);
            let field = u64::from(64 - fmask.leading_zeros());
            let size = num("#pinctrl-cells").unwrap_or(if bits { 2 } else { 1 }) as usize + 1;
            let p = if bits {
                "pinctrl-single,bits"
            } else {
                "pinctrl-single,pins"
            };
            let function = config.name.split('@').next().map(String::from);
            let entries = cells(p);
            read |= entries.is_some();
            for e in entries.unwrap_or_default().chunks(size) {
                let Some(offset) = e[0] else { continue };
                let (first, mut mask) = match (bits, e.get(2).copied().flatten()) {
                    (false, _) if width >= 8 => (offset / (width / 8), 0),
                    (true, Some(mask)) if field > 0 => (offset * 8 / field, mask),
                    _ => continue,
                };
                let mut pins = if bits { Vec::new() } else { vec![first] };
                while mask != 0 {
                    let bit = mask.trailing_zeros();
                    let at = fmask << bit;
                    if mask & at == 0 {
                        break;
                    }
                    // A field the mask covers in part sets no pin.
                    if mask & at == at {
                        pins.push(first + u64::from(bit) / field);
                    }
                    mask &= !at;
                }
                let pins = pins.into_iter().map(|p| name(&format!("PIN{p}")));
                out.extend(pins.map(|p| (p, function.clone())));
            }
        }
        let strs = |p: &str| group.prop(p).map(|p| p.strs().collect::<Vec<_>>());
        // samsung,pins = "gpa0-0", ... and samsung,pin-function = <N> (samsung_dt_subnode_to_map):
        // each pin a group of its own, muxed to the function named after the node
        // (samsung_pinctrl_create_function), 0 and 1 its GPIO input and output
        // (EXYNOS_PIN_FUNC_INPUT and _OUTPUT, exynos-pinctrl.h).
        if let Some(pins) = strs("samsung,pins") {
            read = true;
            let f = cells("samsung,pin-function").and_then(|c| c.first().copied().flatten());
            if let Some(f) = f {
                let function = if f <= 1 { GPIO } else { group.name.as_str() };
                out.extend(pins.iter().map(|p| (name(p), Some(function.into()))));
            }
        }
        for v in PREFIXES {
            // The kernel muxes the pins when the node names any, else its groups.
            let named = (strs(&format!("{v}pins")).filter(|n| !n.is_empty()))
                .or_else(|| strs(&format!("{v}groups")).filter(|n| !n.is_empty()));
            let Some(named) = named else { continue };
            read = true;
            let function = strs(&format!("{v}function")).and_then(|f| f.first().copied());
            if let Some(f) = function {
                out.extend(named.iter().map(|n| (name(n), Some(f.to_string()))));
            }
        }
    }
    read.then_some(out)
}

/// Whether another device may mux pin `pin` of a kernel tree once a device muxed it to
/// `function`: pin_request in pinmux.c lets it when the pin's function is one its driver's
/// function_is_gpio says is a GPIO, as the `gpio` and `egpio` functions of the Qualcomm TLMM
/// drivers (MSM_GPIO_PIN_FUNCTION, pinctrl-msm.h) and the `gpio` one of BCM2712
/// (pinctrl-brcmstb-bcm2712.c).
pub fn gpio_function(doc: &Doc, pin: &Pin, function: Option<&str>) -> bool {
    let Port::Name(row, _) = pin.port else {
        return false;
    };
    // The TLMM drivers that name their gpio function with MSM_PIN_FUNCTION.
    let plain = [
        "qcom,apq8064-pinctrl",
        "qcom,apq8084-pinctrl",
        "qcom,ipq4019-pinctrl",
        "qcom,ipq8064-pinctrl",
    ];
    let tlmm = |c: &str| {
        c.starts_with("qcom,")
            && (c.ends_with("-tlmm") || c.ends_with("-pinctrl"))
            && !c.contains("lpass")
            && !plain.contains(&c)
    };
    let brcmstb = |c: &str| c.starts_with("brcm,bcm2712");
    let ctl = doc.node_at(row).into_iter().flat_map(|n| n.compatibles());
    match function {
        Some("gpio") => ctl.into_iter().any(|c| tlmm(c) || brcmstb(c)),
        Some("egpio") => ctl.into_iter().any(tlmm),
        _ => false,
    }
}

/// Whether the kernel's debugfs names a pin of kernel pin controller `ctl` the way the tree
/// does: by the group its mux setting holds when the tree names pins and groups by string, and
/// else by the pin's own name; `None` for the STM32 controllers, whose GPIO lines name them.
pub fn by_group(ctl: &Node) -> Option<bool> {
    let stm32 = ctl.compatibles().any(|c| KERNEL.iter().any(|l| l.ctl == c));
    // Rockchip, AT91 and pinctrl-single name a group after its configuration node.
    let own = matches!(kernel_vendor(ctl), Some("rockchip" | "at91" | "pcs"));
    (!stm32).then_some(!own)
}

/// The vendor of kernel pin controller `ctl` whose cells [`kernel_pins`] reads by its own
/// layout, by its compatible.
fn kernel_vendor(ctl: &Node) -> Option<&'static str> {
    ctl.compatibles().find_map(|c| match c {
        _ if c.starts_with("rockchip,") && c.ends_with("-pinctrl") => Some("rockchip"),
        _ if c.starts_with("samsung,") && c.ends_with("-pinctrl") => Some("samsung"),
        "axis,artpec8-pinctrl"
        | "axis,artpec9-pinctrl"
        | "google,gs101-pinctrl"
        | "tesla,fsd-pinctrl" => Some("samsung"),
        "brcm,bcm2835-gpio" | "brcm,bcm2711-gpio" | "brcm,bcm7211-gpio" => Some("bcm2835"),
        "atmel,at91rm9200-pinctrl"
        | "atmel,at91sam9x5-pinctrl"
        | "atmel,sama5d3-pinctrl"
        | "microchip,sam9x60-pinctrl" => Some("at91"),
        "atmel,sama5d2-pinctrl" | "microchip,sama7d65-pinctrl" | "microchip,sama7g5-pinctrl" => {
            Some("pio4")
        }
        "pinctrl-single" | "pinconf-single" => Some("pcs"),
        _ if c.ends_with("-padconf") => Some("pcs"),
        _ => None,
    })
}

/// The kernel's name of line N of a GPIO controller, if the line has one.
type LineNames<'a> = Box<dyn Fn(u64) -> Option<String> + 'a>;

/// The kernel's names of the lines of GPIO controller `n` under pin controller `up`, when
/// [`kernel_pins`] names that controller's pins: the controller's row and the name of line N.
/// A Rockchip bank is bank K by its alias gpioK, else by its place among the controller's GPIO
/// banks without one (rockchip_gpio_probe), and its line N pin N of the bank.
fn kernel_bank<'a>(doc: &'a Doc, up: &'a Node, n: &'a Node) -> Option<(usize, LineNames<'a>)> {
    // A BCM2835 pin controller is its own GPIO controller, its line N pin gpioN, and so is a
    // PIO4 one, its line N pin N (atmel_pinctrl_probe).
    match kernel_vendor(n) {
        Some("bcm2835") => return Some((n.row, Box::new(|line| Some(format!("gpio{line}"))))),
        Some("pio4") => {
            let name = |n: u64| Some(format!("P{}{}", char::from(b'A' + (n / 32) as u8), n % 32));
            return Some((n.row, Box::new(name)));
        }
        _ => {}
    }
    // gpio-ranges = <&pinctrl line pin count> into a pinctrl-single controller
    // (of_gpiochip_add_pin_range, gpiolib-of.c): line `line` + i is that controller's pin
    // `pin` + i, which the kernel names PIN<number> (pinctrl_register_one_pin, core.c).
    let ranges = n.prop("gpio-ranges");
    let cells: Vec<&Cell> = ranges.map_or(Vec::new(), |p| binding::cells(p).collect());
    let mut to = None;
    let mut ranges = Vec::new();
    for c in cells.chunks(4) {
        let (Some(Cell::Ref(r)), Some(&[line, pin, count])) = (
            c.first(),
            (c[1..].iter())
                .map(|c| number(c))
                .collect::<Option<Vec<_>>>()
                .as_deref()
                .and_then(|v| <&[u64; 3]>::try_from(v).ok()),
        ) else {
            continue;
        };
        let pcs = binding::target(doc, r).filter(|t| kernel_vendor(t) == Some("pcs"));
        if let Some(t) = pcs.filter(|t| to.is_none_or(|row| row == t.row)) {
            to = Some(t.row);
            ranges.push((line, pin, count));
        }
    }
    if let Some(row) = to {
        let name = move |l: u64| {
            let (line, pin, _) = ranges
                .iter()
                .find(|&&(at, _, n)| (at..at + n).contains(&l))?;
            Some(format!("PIN{}", pin + l - line))
        };
        return Some((row, Box::new(name)));
    }
    match kernel_vendor(up)? {
        "rockchip" => {
            let banks = (up.children.iter())
                .filter(|c| c.prop("gpio-controller").is_some() && alias(doc, c, "gpio").is_none());
            let at = || {
                banks
                    .clone()
                    .position(|c| c.path == n.path)
                    .map(|i| i as u64)
            };
            let bank = alias(doc, n, "gpio").or_else(at)?;
            Some((
                up.row,
                Box::new(move |line| Some(format!("gpio{bank}-{line}"))),
            ))
        }
        // An AT91 bank is bank K by its alias gpioK (at91_gpio_probe), its line N pin K * 32 + N.
        "at91" => {
            let bank = alias(doc, n, "gpio").filter(|&b| b < 26)?;
            let bank = char::from(b'A' + bank as u8);
            Some((
                up.row,
                Box::new(move |line| Some(format!("pio{bank}{line}"))),
            ))
        }
        // A Samsung bank is the node named after it, maybe with -gpio-bank after
        // (samsung_banks_node_get), and its line N is pin <bank>-N.
        "samsung" => {
            let bank = n.name.strip_suffix("-gpio-bank").unwrap_or(&n.name);
            Some((up.row, Box::new(move |line| Some(format!("{bank}-{line}")))))
        }
        _ => None,
    }
}

/// The number N of alias `stem`N that points at node `n`, as of_alias_get_id reads it.
fn alias(doc: &Doc, n: &Node, stem: &str) -> Option<u64> {
    let aliases = doc.find_path("/aliases")?;
    aliases.props.iter().find_map(|p| {
        let id = p.name.strip_prefix(stem)?.parse().ok()?;
        let path = p.strs().next().and_then(|s| doc.find_path(s));
        let to = path.or_else(|| binding::target(doc, p.refs().first()?))?;
        (to.path == n.path).then_some(id)
    })
}

/// The line that says pin controller `ctl`'s cells are not read, as the Pins part shows it.
pub fn not_decoded(ctl: &Node) -> String {
    format!("{} not decoded yet: GPIO only", crate::check::who(ctl))
}

fn at(port: Port, pin: u64) -> Pin {
    Pin { port, pin }
}

/// Port `p` by letter, pin `n`: PA5.
fn pa(_: &Map, p: u64, n: u64) -> Option<Pin> {
    Some(at(Port::Letter("P", p), n))
}

/// GPIO ports that sit one register block apart from port 0 up, under a node with the
/// compatible or with it themselves, and how their vendor names port `p`.
const BLOCKS: &[(&str, Naming)] = &[
    ("st,stm32-pinctrl", letter),
    ("st,stm32f1-pinctrl", letter),
    ("atmel,sam-pinctrl", letter),
    ("infineon,pinctrl", |p| (Port::Number("P", p, '.'), 0)),
    ("silabs,gpio", letter),
    // ESP32 counts its pins in one row: GPIO controller instance N starts at pin 32 * N
    // (esp_gpio_port_pad, gpio_esp32.c).
    ("espressif,esp32-gpio", |p| {
        (Port::Flat("GPIO", 10, 0), 32 * p)
    }),
    ("atmel,sam0-pinctrl", letter),
    ("microchip,port-g1-pinctrl", letter),
    // MEC GPIO banks of 32: gpio_000_036, gpio_040_076...
    ("microchip,xec-pinctrl", |p| {
        (Port::Flat("GPIO", 8, 3), 32 * p)
    }),
    ("gd,gd32-pinctrl-af", letter),
    ("gd,gd32-pinctrl-afio", letter),
    ("nuvoton,numaker-gpio", letter),
    ("infineon,xmc4xxx-pinctrl", |p| {
        (Port::Number("P", p, '.'), 0)
    }),
    ("adi,max32-gpio", |p| (Port::Number("P", p, '.'), 0)),
    ("raspberrypi,pico-gpio-port", |p| {
        (Port::Flat("GPIO", 10, 0), 32 * p)
    }),
    // KB1200 banks of 32: gpio0x1x, gpio2x3x...
    ("ene,kb1200-pinctrl", |p| {
        (Port::Flat("GPIO", 16, 2), 32 * p)
    }),
    // RTS5912 banks of 16, a register each: GPIO052 is line 4 of the fourth.
    ("realtek,rts5912-pinctrl", |p| {
        (Port::Flat("GPIO", 10, 3), 16 * p)
    }),
    ("ambiq,gpio-bank", |p| (Port::Flat("GPIO", 10, 0), 32 * p)),
    // BCM2711 banks: GPIO0 to GPIO27, then GPIO28 on.
    ("brcm,bcm2711-gpio", |p| (Port::Flat("GPIO", 10, 0), 28 * p)),
];

/// The function of a pin that a pinctrl state hands to the GPIO controller, as an i.MX
/// state that selects a pad's GPIO1_IO09 function does for a PHY's reset-gpios.
pub const GPIO: &str = "GPIO";

/// How a vendor names port `p`: the port, and the port's pin that is the controller's line 0.
type Naming = fn(u64) -> (Port, u64);

/// Port `p` by letter: PA.
fn letter(p: u64) -> (Port, u64) {
    (Port::Letter("P", p), 0)
}

/// The GPIO ports of a tree, by controller path.
pub struct Map<'a> {
    /// Each controller's port and the port's pin its line 0 is.
    ports: HashMap<&'a str, (Port, u64)>,
    /// Kinetis ports go by number, as on MCX (P0_5), rather than by letter (PTA5).
    mcx: bool,
    /// The GPIO ports are LPC ones, whose pins IOCON counts port * 32 + pin.
    lpc: bool,
    /// i.MX GPIO lines by controller path and line: the mux register of their pad.
    lines: HashMap<(&'a str, u64), u64>,
    /// i.MX pad names by mux register.
    pads: HashMap<u64, String>,
    /// A kernel tree: its cells read by [`KERNEL`], its ports by [`stm32_bank`].
    linux: bool,
    /// The kernel GPIO controllers whose lines are pins of a pin controller [`kernel_pins`]
    /// reads: the pin controller's row and the kernel's name of line N.
    names: HashMap<&'a str, (usize, LineNames<'a>)>,
}

/// An i.MX GPIO function node's name: the pad, then the GPIO port and line, as in
/// IOMUXC_GPIO_AD_B0_12_GPIO1_IO12, IOMUXC1_SD2_CLK_GPIO_IO_GPIO3_IO01 or
/// MX7D_PAD_GPIO1_IO12__GPIO1_IO12; the LPSR and SNVS pads after the name of their IOMUXC, as in
/// IOMUXC_LPSR_GPIO_LPSR_00_GPIO12_IO00.
static PAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:IOMUXC\d*(?:_LPSR|_SNVS)?|MX\w+?_PAD)_(\w+?)_+(?:GPIO_IO_)?GPIO(?:_MUX)?\d+_IO(\d+)(?:_CM7)?$")
        .unwrap()
});

impl<'a> Map<'a> {
    /// The port of each GPIO controller in `doc`. The ports of [`BLOCKS`] sit under one node a
    /// register block apart, so the step between the lowest addresses numbers them; a Nordic
    /// port has a `port` property. A Kinetis GPIO controller points at its port, and the
    /// port's label `porta`, `portb`... gives the number pinctrl_nxp_port.c knows it by; an
    /// RV32M1 one does the same. On a kernel tree (`linux`) only the STM32 banks get ports, by
    /// [`stm32_bank`]; the lines of other controllers keep the controller's name.
    pub fn new(doc: &'a Doc, linux: bool) -> Self {
        let mut out = HashMap::new();
        let ctrl = |n: &Node| n.prop("gpio-controller").is_some();
        let other = |n: &Node| {
            let name = n.labels.first().unwrap_or(&n.name).clone();
            (Port::Other(n.row, name), 0)
        };
        let mut names = HashMap::new();
        if linux {
            for n in doc.walk().filter(|n| ctrl(n)) {
                let up = n.path.rsplit_once('/');
                let up = up.and_then(|(p, _)| doc.find_path(if p.is_empty() { "/" } else { p }));
                let stm32 =
                    up.is_some_and(|p| p.compatibles().any(|c| KERNEL.iter().any(|l| l.ctl == c)));
                let port = stm32.then(|| stm32_bank(n)).flatten();
                out.insert(n.path.as_str(), port.unwrap_or_else(|| other(n)));
                if let Some(bank) = up.and_then(|up| kernel_bank(doc, up, n)) {
                    names.insert(n.path.as_str(), bank);
                }
            }
            let (mcx, lpc, lines, pads) = (false, false, HashMap::new(), HashMap::new());
            return Map {
                ports: out,
                mcx,
                lpc,
                lines,
                pads,
                linux,
                names,
            };
        }
        let address = |n: &Node, p| Some(binding::regs(n.prop("reg")?, Some(p))?.first()?.0);
        let kinetis_port = |n: &Node| {
            let to = n
                .prop("nxp,kinetis-port")
                .or(n.prop("openisa,rv32m1-port"))?;
            let port = binding::target(doc, to.refs().first()?)?;
            let letter = port.labels.iter().find_map(|l| l.strip_prefix("port"))?;
            Some(u64::from(letter.as_bytes().first()?.checked_sub(b'a')?))
        };
        // MCX labels its GPIO controllers gpio0, gpio1..., Kinetis gpioa, gpiob...
        let digit = |n: &Node| {
            n.labels
                .first()
                .is_some_and(|l| l.ends_with(char::is_numeric))
        };
        let mcx = doc.walk().any(|n| kinetis_port(n).is_some() && digit(n));
        // An i.MX GPIO controller lists the pad of each line in `pinmux` (nxp,imx-gpio.yaml); the
        // pad's GPIO function node names the pad and the line, since a port may skip lines.
        let (mut lines, mut pads) = (HashMap::new(), HashMap::new());
        for n in doc.walk().filter(|n| ctrl(n)) {
            let refs = n.prop("pinmux").map_or(Vec::new(), |p| p.refs());
            for (i, r) in refs.into_iter().enumerate() {
                let Some((t, mux)) = iomuxc(doc, r) else {
                    continue;
                };
                let line = match PAD.captures(&t.name) {
                    Some(c) => {
                        pads.entry(mux).or_insert_with(|| c[1].to_string());
                        c[2].parse().unwrap_or(i as u64)
                    }
                    None => i as u64,
                };
                lines.insert((n.path.as_str(), line), mux);
            }
        }
        for (p, &(compat, name)) in doc.walk().flat_map(|p| BLOCKS.iter().map(move |b| (p, b))) {
            let has = |n: &Node| n.compatibles().any(|c| c == compat);
            let mut at: Vec<(u128, &Node)> = (p.children.iter())
                .filter(|c| ctrl(c) && (has(p) || has(c)))
                .filter_map(|c| Some((address(c, p)?, c)))
                .collect();
            at.sort_unstable_by_key(|&(a, c)| (a, c.path.as_str()));
            let step = at.windows(2).map(|w| w[1].0 - w[0].0).min();
            for &(a, c) in &at {
                // STM32MP2's gpioz sits far from gpioa..gpiok; STM32 labels name every port.
                let labelled =
                    c.labels
                        .iter()
                        .find_map(|l| match l.strip_prefix("gpio")?.as_bytes() {
                            [b @ b'a'..=b'z'] if compat.starts_with("st,stm32") => {
                                Some(u64::from(b - b'a'))
                            }
                            _ => None,
                        });
                let stepped = ((a - at[0].0) / step.unwrap_or(1).max(1)) as u64;
                out.insert(c.path.as_str(), name(labelled.unwrap_or(stepped)));
            }
        }
        for n in doc.walk().filter(|n| ctrl(n)) {
            if !out.contains_key(n.path.as_str()) {
                let port = (kinetis_port(n).map(|p| (kinetis(mcx, p), 0)))
                    .or_else(|| own_port(n))
                    .unwrap_or_else(|| other(n));
                out.insert(n.path.as_str(), port);
            }
        }
        let lpc = doc
            .walk()
            .any(|n| n.compatibles().any(|c| c == "nxp,lpc-gpio-port"));
        Map {
            ports: out,
            mcx,
            lpc,
            lines,
            pads,
            linux,
            names,
        }
    }

    /// The line of GPIO controller `ctrl` that specifier `spec` names: its first cell, and on a
    /// kernel tree every cell but the flags of a controller with more than two, as Allwinner's
    /// bank and pin, which then shows as `pio 1 5`.
    pub fn line(&self, ctrl: &Node, spec: &[u64]) -> Option<Pin> {
        let (Some((Port::Other(row, name), _)), [at @ .., pin, _]) =
            (self.ports.get(ctrl.path.as_str()), spec)
        else {
            return self.gpio(ctrl, *spec.first()?);
        };
        if !self.linux || at.is_empty() {
            return self.gpio(ctrl, spec[0]);
        }
        let at: Vec<String> = at.iter().map(u64::to_string).collect();
        let port = Port::Other(*row, format!("{name} {}", at.join(" ")));
        Some(Pin { port, pin: *pin })
    }

    /// Line `line` of GPIO controller `ctrl`.
    pub fn gpio(&self, ctrl: &Node, line: u64) -> Option<Pin> {
        let named = self.names.get(ctrl.path.as_str());
        if let Some((row, Some(name))) = named.map(|(row, name)| (row, name(line))) {
            let port = Port::Name(*row, Natural(name));
            return Some(Pin { port, pin: 0 });
        }
        if let Some(&mux) = self.lines.get(&(ctrl.path.as_str(), line)) {
            return Some(self.pad(mux));
        }
        let (port, first) = self.ports.get(ctrl.path.as_str())?.clone();
        Some(Pin {
            port,
            pin: first + line,
        })
    }

    /// The i.MX pad with mux register `mux`, by its name when a GPIO line gives one.
    fn pad(&self, mux: u64) -> Pin {
        let name = self.pads.get(&mux).cloned();
        Pin {
            port: Port::Pad(name.unwrap_or_else(|| format!("pad {mux:#x}"))),
            pin: mux,
        }
    }

    /// The pins pinctrl configuration node `config` sets, with their functions: the `pinmux`
    /// cells of it and its groups as [`Map::decode`] reads them, and Nordic `psels` cells.
    /// `functions` names Nordic pin functions by number (see [`nrf_functions`]); `written` gives
    /// a property as its file writes it, for the macro names that spell other vendors' functions.
    pub fn pinctrl(
        &self,
        doc: &Doc,
        config: &Node,
        functions: &HashMap<u64, String>,
        written: &dyn Fn(&Property) -> Option<String>,
    ) -> Vec<(Pin, Option<String>)> {
        let mut out = Vec::new();
        let parent = config
            .path
            .rsplit_once('/')
            .and_then(|(p, _)| doc.find_path(p));
        let layout = parent.and_then(|p| {
            let mut c = p.compatibles();
            let table = if self.linux { KERNEL } else { LAYOUTS };
            c.find_map(|c| table.iter().find(|l| l.ctl == c))
        });
        if self.linux && layout.is_none() {
            let ctl = controller(doc, config);
            return ctl.and_then(|c| kernel_pins(c, config)).unwrap_or_default();
        }
        for group in std::iter::once(config).chain(&config.children) {
            // Nordic calls the cells `psels`, Silicon Labs `pins`.
            let p = ["pinmux", "pins", "psels"].into_iter();
            let Some(p) = p.filter_map(|name| group.prop(name)).next() else {
                continue;
            };
            let cells: Vec<&Cell> = binding::cells(p).collect();
            let written = written(p).unwrap_or_default();
            let words = written.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            let macros: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
            for (i, v) in cells.iter().enumerate() {
                // An i.MX cell points at a pad function node: the pad, then the signal, as in
                // IOMUXC_GPIO_AD_B0_12_LPUART1_TX, whose function follows the peripheral, or
                // IOMUXC1_UART1_TXD_LPUART_TX_LPUART1_TX, whose function follows the instance.
                let pad = match v {
                    Cell::Ref(r) => iomuxc(doc, r),
                    _ => None,
                };
                if let Some((t, mux)) = pad {
                    let pin = self.pad(mux);
                    let signal = t.name.split_once(&pin.to_string()).map(|(_, s)| s);
                    let parts: Vec<&str> = signal.unwrap_or_default().split('_').skip(1).collect();
                    let numbered = parts.iter().position(|p| p.contains(char::is_numeric));
                    let at = numbered.filter(|i| i + 1 < parts.len()).unwrap_or(0);
                    let function = match PAD.is_match(&t.name) {
                        true => Some(GPIO.to_string()),
                        false => parts
                            .get(at + 1..)
                            .filter(|f| !f.is_empty())
                            .map(|f| f.join("_")),
                    };
                    out.push((pin, function));
                    continue;
                }
                let (Some(l), Some(v)) = (layout, number(v)) else {
                    continue;
                };
                let field = |(shift, mask): (u32, u64)| (v >> shift) & mask;
                let pin = (l.name)(self, field(l.port), field(l.pin));
                let Some(pin) = pin.filter(|_| !(l.skip)(v)) else {
                    continue;
                };
                // NRF_PSEL: the function in bits 24 to 31.
                if l.ctl == "nordic,nrf-pinctrl" {
                    out.push((pin, functions.get(&((v >> 24) & 0xff)).cloned()));
                    continue;
                }
                // The name that spells the function: the configuration node's, such as
                // uart4_tx_pd6, else the macro the cell is written as, such as UART0_TX_PTB17.
                if l.spelled == Spelled::Mode {
                    out.push((pin, stm32_mode(v)));
                    continue;
                }
                let name = match l.spelled {
                    Spelled::Node | Spelled::NodeFirst => Some(config.name.as_str()),
                    _ => macros
                        .get(i)
                        .filter(|_| macros.len() == cells.len())
                        .copied(),
                };
                let first = matches!(l.spelled, Spelled::First | Spelled::NodeFirst);
                let function = name.and_then(|n| function(n, &pin.to_string(), first));
                out.push((pin, function));
            }
        }
        out
    }
}

/// The i.MX pad function node reference `r` points at, and the pad's mux register: the first
/// cell of the node's `pinmux` under an nxp,imx-iomuxc node.
fn iomuxc<'d>(doc: &'d Doc, r: &str) -> Option<(&'d Node, u64)> {
    let t = binding::target(doc, r)?;
    let parent = doc.find_path(t.path.rsplit_once('/')?.0)?;
    parent.compatibles().find(|c| *c == "nxp,imx-iomuxc")?;
    Some((t, number(binding::cells(t.prop("pinmux")?).next()?)?))
}

/// The port GPIO controller `n` gives itself: a Nordic or Renesas RA one by its `port`, an LPC
/// one by its `reg`.
fn own_port(n: &Node) -> Option<(Port, u64)> {
    let is = |c: &str| n.compatibles().any(|x| x == c);
    Some(match () {
        _ if n.compatibles().any(|c| c.starts_with("nordic,")) => {
            (Port::Number("P", binding::num(n, "port")?, '.'), 0)
        }
        _ if is("nxp,lpc-gpio-port") => (Port::Number("PIO", binding::num(n, "reg")?, '_'), 0),
        _ if is("renesas,ra-gpio-ioport") => (Port::Hex(binding::num(n, "port")?), 0),
        _ => return None,
    })
}

/// Kinetis port `p`: PTA on Kinetis, P0 on MCX.
fn kinetis(mcx: bool, p: u64) -> Port {
    match mcx {
        true => Port::Number("P", p, '_'),
        false => Port::Letter("PT", p),
    }
}

/// The function a name gives a pin: uart4_tx_pd6 and PB3A_CAN0_RX name the peripheral, the
/// function and the pin. The name without the parts that spell the pin, as many as the pin
/// `shown` has (P2_1 and P6.0 two), at its start when `first`, and without the peripheral;
/// `None` unless the pin's parts end in the number that ends `shown`.
fn function(name: &str, shown: &str, first: bool) -> Option<String> {
    let all: Vec<&str> = name.split('_').collect();
    let parts = shown.split(['_', '.']).count();
    let (spelled, rest) = match first {
        true => (all.get(..parts)?, &all[parts..]),
        false => {
            let at = all.len().checked_sub(parts)?;
            (&all[at..], &all[..at])
        }
    };
    // The number a spelling ends in, letters after it left out: 30 in PD30X, 4 in gpio004.
    let end = |s: &str| {
        let s = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let digits = s.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        s[digits..].parse::<u64>().ok()
    };
    let end = end(&spelled.join("_")).filter(|&n| Some(n) == end(shown));
    (end.is_some() && rest.len() > 1).then(|| rest[1..].join("_").to_uppercase())
}

pub fn number(c: &Cell) -> Option<u64> {
    match c {
        Cell::Num(n) => Some(*n),
        _ => None,
    }
}

/// Nordic pin function names by number, from Zephyr's `nrf-pinctrl.h` under `zephyr_base`, as
/// the pins show them: `TX` for `NRF_FUN_UART_TX`. Empty when the header cannot be read.
pub fn nrf_functions(zephyr_base: &Path) -> HashMap<u64, String> {
    static DEFINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^#define NRF_FUN_[A-Z0-9]+_(\w+)\s+(\d+)U").unwrap());
    let header = zephyr_base.join("include/zephyr/dt-bindings/pinctrl/nrf-pinctrl.h");
    let text = std::fs::read_to_string(header).unwrap_or_default();
    (DEFINE.captures_iter(&text))
        .filter_map(|c| Some((c[2].parse().ok()?, c[1].to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::parse;

    /// The claims of tree `src` as pin, node and function or property, its `pinmux` and `pins`
    /// properties written as `written`.
    fn shown(src: &str, written: &str) -> Vec<String> {
        let doc = parse(src);
        let written = |p: &Property| p.name.starts_with("pin").then(|| written.to_string());
        let all = crate::conflict::claims(&doc, &HashMap::new(), &written, false, Some(false));
        all.iter().map(show).collect()
    }

    /// A claim as pin, node and function or property.
    fn show(c: &crate::conflict::Claim) -> String {
        format!("{} {} {}", c.pin, c.who(), c.what())
    }

    /// A kernel tree's STM32 cells as the kernel's STM32_PINMUX packs them, the function the
    /// cell's mode; a bank's port from its first gpio-ranges entry, else its st,bank-name. Only
    /// the default state claims pins; one node's pinctrl and GPIO on one pin, and a disabled node,
    /// do not conflict.
    /// Read as a Zephyr tree, the kernel's cells give no pin.
    #[test]
    fn kernel_stm32_pins() {
        // STM32_PINMUX('D', 6, AF8) and ('D', 8, AF8), their ANALOG sleep state, ('D', 2, AF12),
        // ('Z', 4, AF6).
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            pinctrl: pinctrl@50002000 { compatible = "st,stm32mp135-pinctrl";
                #address-cells = <1>; #size-cells = <1>; ranges = <0 0x50002000 0x8400>;
                gpioa: gpio@50002000 { gpio-controller; #gpio-cells = <2>; reg = <0x0 0x400>;
                    st,bank-name = "GPIOA"; gpio-ranges = <&pinctrl 0 0 16>;
                    hog { gpio-hog; gpios = <5 0>; output-high; }; };
                gpiod: gpio@50005000 { gpio-controller; #gpio-cells = <2>; reg = <0x3000 0x400>;
                    st,bank-name = "GPIOD"; };
                gpioh: gpio@50009000 { gpio-controller; #gpio-cells = <2>; reg = <0x7000 0x400>;
                    st,bank-name = "GPIOX"; gpio-ranges = <&pinctrl 2 114 12>; };
                uart4_pins: uart4-0 { pins1 { pinmux = <0x3609>; }; pins2 { pinmux = <0x3809>; }; };
                uart4_sleep: uart4-sleep-0 { pins { pinmux = <0x3611>, <0x3811>; }; };
                sdmmc1_pins: sdmmc1-0 { pins { pinmux = <0x320d>; }; };
            };
            pinctrl_z: pinctrl@54004000 { compatible = "st,stm32mp157-z-pinctrl";
                #address-cells = <1>; #size-cells = <1>; ranges = <0 0x54004000 0x400>;
                gpioz: gpio@54004000 { gpio-controller; #gpio-cells = <2>; reg = <0 0x400>;
                    st,bank-name = "GPIOZ"; gpio-ranges = <&pinctrl_z 0 400 8>; };
                i2c4_pins: i2c4-0 { pins { pinmux = <0x19407>; }; };
            };
            uart4: serial@40010000 { pinctrl-names = "default", "sleep";
                pinctrl-0 = <&uart4_pins>; pinctrl-1 = <&uart4_sleep>; };
            sdmmc1: mmc@58005000 { pinctrl-names = "default"; pinctrl-0 = <&sdmmc1_pins>;
                cd-gpios = <&gpiod 2 0>; };
            i2c4: i2c@5c002000 { pinctrl-names = "default"; pinctrl-0 = <&i2c4_pins>; };
            spi5: spi@44009000 { pinctrl-names = "default"; pinctrl-0 = <&uart4_pins>;
                status = "disabled"; };
        };
        keys { compatible = "gpio-keys"; key: key { gpios = <&gpiod 6 0>; }; };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpioh 2 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "PA5 hog gpios",
                "PD2 sdmmc1 AF12",
                "PD2 sdmmc1 cd-gpios",
                "PD6 uart4 AF8",
                "PD6 spi5 AF8",
                "PD6 key gpios",
                "PD8 uart4 AF8",
                "PD8 spi5 AF8",
                "PH2 led gpios",
                "PZ4 i2c4 AF6",
            ]
        );
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs.iter().map(|(a, b)| (a.who(), b.who())).collect();
        assert_eq!(found, [("uart4", "key")]);
        let zephyr = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
        assert!(zephyr.iter().all(|c| c.state.is_none()));
    }

    /// On a kernel tree a line of a controller with three GPIO cells is every cell but the
    /// flags, Allwinner's bank and pin; a Zephyr tree reads the first cell.
    #[test]
    fn kernel_lines_of_three_cells() {
        let src = r#"/ { pio: pinctrl@1c20800 { compatible = "allwinner,sun8i-h3-pinctrl";
                gpio-controller; #gpio-cells = <3>; };
            leds { compatible = "gpio-leds"; a { gpios = <&pio 1 5 0>; };
                b { gpios = <&pio 2 5 0>; }; }; };"#;
        let doc = parse(src);
        let shown = |linux| {
            let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, linux, Some(false));
            all.iter().map(show).collect::<Vec<_>>()
        };
        assert_eq!(shown(true), ["pio 1 5 a gpios", "pio 2 5 b gpios"]);
        assert_eq!(shown(false), ["pio 1 a gpios", "pio 2 b gpios"]);
    }

    /// The kernel's regulators may share an enable GPIO, whatever their driver names it, also
    /// with a hog; a key and an LED may not, nor regulators on Zephyr.
    #[test]
    fn kernel_regulators_share_an_enable_gpio() {
        let src = r#"/ { gpio1: gpio@1 { gpio-controller; #gpio-cells = <2>;
                h { gpio-hog; gpios = <5 0>; }; };
            a { compatible = "regulator-fixed"; gpio = <&gpio1 3 0>; };
            b { compatible = "regulator-gpio"; enable-gpios = <&gpio1 3 0>; };
            pmic { ldo { regulator-name = "c"; maxim,ena-gpios = <&gpio1 3 0>; }; };
            d { compatible = "regulator-fixed"; gpios = <&gpio1 5 0>; };
            keys { compatible = "gpio-keys"; key { gpios = <&gpio1 4 0>; }; };
            leds { compatible = "gpio-leds"; led { gpios = <&gpio1 4 0>; }; }; };"#;
        let doc = parse(src);
        let found = |linux| {
            let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, linux, Some(false));
            let shared = crate::conflict::shared(&doc, &all);
            (shared.iter())
                .map(|(a, b, why)| format!("{} {} {}", a.who(), b.who(), why.unwrap_or("-")))
                .collect::<Vec<_>>()
        };
        let share = "regulators share an enable GPIO";
        assert_eq!(
            found(true),
            [
                format!("a b {share}"),
                format!("a ldo {share}"),
                "key led -".into(),
                "h d a regulator shares a hog's line".into(),
            ]
        );
        assert!(
            found(false).iter().all(|f| f.ends_with(" -")),
            "{:?}",
            found(false)
        );
    }

    /// A kernel built with CONFIG_GPIO_SHARED shares a line two nodes name, but not with a hog,
    /// between a key and a node that drives it, or on a controller of three cells; without the
    /// configuration such a pair is a warning. Drivers that ask for a line others may share, peer
    /// hubs, and a card with its host's power sequence share it on any kernel.
    #[test]
    fn kernel_shared_lines() {
        let src = r#"/ { gpio1: gpio@1 { gpio-controller; #gpio-cells = <2>;
                h { gpio-hog; gpios = <6 0>; }; };
            pio: pinctrl@2 { gpio-controller; #gpio-cells = <3>; };
            amp1 { reset-gpios = <&gpio1 3 0>; }; amp2 { reset-gpios = <&gpio1 3 0>; };
            keys { compatible = "gpio-keys"; key { gpios = <&gpio1 4 0>; }; };
            cam { reset-gpios = <&gpio1 4 0>; };
            phy1 { coma-mode-gpios = <&gpio1 5 0>; }; phy2 { coma-mode-gpios = <&gpio1 5 0>; };
            e { enable-gpios = <&gpio1 6 0>; };
            panel { compatible = "panel-mipi-dbi-spi"; dc-gpios = <&gpio1 7 0>; };
            reg { regulator-name = "r"; enable-gpios = <&gpio1 7 0>; };
            aic { compatible = "ti,tlv320aic3x"; reset-gpios = <&gpio1 8 0>; };
            pcm { compatible = "ti,pcm3168a"; reset-gpios = <&gpio1 8 0>; };
            hub1: hub1 { peer-hub = <&hub2>; reset-gpios = <&gpio1 9 0>; };
            hub2: hub2 { peer-hub = <&hub1>; reset-gpios = <&gpio1 9 0>; };
            seq: seq { compatible = "mmc-pwrseq-simple"; reset-gpios = <&gpio1 10 0>; };
            mmc { mmc-pwrseq = <&seq>; wifi { reset-gpios = <&gpio1 10 0>; }; };
            p { reset-gpios = <&pio 1 3 0>; }; q { reset-gpios = <&pio 1 3 0>; }; };"#;
        let doc = parse(src);
        let claims =
            |shares| crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, shares);
        let found = |shares| {
            let all = claims(shares);
            let shared = crate::conflict::shared(&doc, &all);
            (shared.iter())
                .map(|(a, b, why)| format!("{} {} {}", a.who(), b.who(), why.unwrap_or("-")))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let rest = "key cam -, phy1 phy2 both drivers share the line, h e -, \
                    panel reg both drivers share the line, aic pcm both drivers share the line, \
                    hub1 hub2 peer hubs are one device, \
                    seq wifi the card's power sequence holds the line, p q -";
        let kernel = "amp1 amp2 the kernel shares the line";
        assert_eq!(found(Some(true)), format!("{kernel}, {rest}"));
        assert_eq!(found(Some(false)), format!("amp1 amp2 -, {rest}"));
        assert_eq!(found(None), format!("amp1 amp2 -, {rest}"));
        let severities = |shares| {
            let found = crate::conflict::pins(&doc, &claims(shares), true);
            found
                .iter()
                .map(|p| format!("{:?}", p.severity))
                .collect::<Vec<_>>()
        };
        assert_eq!(severities(None), ["Warning", "Error", "Error", "Error"]);
        assert_eq!(severities(Some(false)), ["Error"; 4]);
    }

    /// The pin controllers of a kernel tree whose cells no row reads, by the nearest node with a
    /// compatible above each configuration a default state selects, once each.
    #[test]
    fn undecoded_pin_controllers() {
        let src = r#"/ { compatible = "board";
            pinctrl { compatible = "mediatek,mt8183-pinctrl", "x";
                uart2 { uart2_xfer: uart2-xfer { pins { pinmux = <0x2101>; }; };
                    uart2_cts: uart2-cts { pins { pinmux = <0x2201>; }; }; }; };
            pinctrl@50002000 { compatible = "st,stm32mp135-pinctrl";
                uart4_pins: uart4-0 { pins { pinmux = <0x3609>; }; }; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&uart2_xfer &uart2_cts>; };
            serial@2 { pinctrl-names = "default"; pinctrl-0 = <&uart4_pins>; }; };"#;
        let doc = parse(src);
        let shown: Vec<String> = undecoded(&doc).into_iter().map(not_decoded).collect();
        assert_eq!(shown, ["pinctrl not decoded yet: GPIO only"]);
    }

    /// The MP135F-DK kernel tree, as dtc annotates it: every STM32 cell decoded, the RTC's pin
    /// by its name, and PA13 both the user button's and the red LED's.
    #[test]
    fn mp135_kernel_pins() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/dtc-origins/stm32mp135f-dk.annotated.dts"
        );
        let doc = parse(&std::fs::read_to_string(file).unwrap());
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert!(shown.contains(&"PD6 uart4 AF8".to_string()), "{shown:?}");
        assert!(shown.contains(&"PH2 goodix GPIO".to_string()), "{shown:?}");
        assert!(
            shown.contains(&"out2_rmp brcmf lsco".to_string()),
            "{shown:?}"
        );
        let mut pins: Vec<&Pin> = all.iter().map(|c| &c.pin).collect();
        pins.dedup();
        assert_eq!(pins.len(), 95);
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs
            .iter()
            .map(|(a, b)| (a.pin.to_string(), a.who(), b.who()))
            .collect();
        assert_eq!(found, [("PA13".to_string(), "button-user", "led-red")]);
        assert!(undecoded(&doc).is_empty());
    }

    /// Kernel configurations that name pins or groups by string, in the generic properties and
    /// in a vendor's own, each by its controller and the kernel's name, in natural order; a
    /// node with no function only sets its pins up. One group of two devices conflicts, unless
    /// both mux it to a GPIO function the driver lets them share; the same name under two
    /// controllers is two pins.
    #[test]
    fn kernel_pins_by_name() {
        let src = r#"/ {
            tlmm: pinctrl@f100000 { compatible = "qcom,sm8550-tlmm";
                uart_tx: tx-state { pins = "gpio10", "gpio2"; function = "qup2_se7"; };
                cfg: cfg-state { pins = "gpio2"; bias-pull-up; };
                en: en-state { pins = "gpio9"; function = "gpio"; }; };
            pmic: gpio@8800 { compatible = "qcom,pm8550-gpio";
                pm: pm-state { pins = "gpio2"; function = "normal"; }; };
            periphs: pinctrl@40 { compatible = "amlogic,meson-g12a-periphs-pinctrl";
                sd: sd { mux { groups = "sdcard_d0_c", "sdcard_clk_c"; function = "sdcard"; };
                    conf { pins = "GPIOC_0"; bias-disable; }; }; };
            pinmux: pinmux@70000868 { compatible = "nvidia,tegra210-pinmux";
                lcd: lcd { pin { nvidia,pins = "lcd_te_py2"; nvidia,function = "displaya"; }; }; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&uart_tx &cfg>; };
            serial@2 { pinctrl-names = "default"; pinctrl-0 = <&uart_tx>; };
            mmc@3 { pinctrl-names = "default"; pinctrl-0 = <&sd>; };
            panel@4 { pinctrl-names = "default"; pinctrl-0 = <&lcd>; };
            reg1 { pinctrl-names = "default"; pinctrl-0 = <&en>; };
            reg2 { pinctrl-names = "default"; pinctrl-0 = <&en>; };
            pm@5 { pinctrl-names = "default"; pinctrl-0 = <&pm>; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "gpio2 serial@1 qup2_se7",
                "gpio2 serial@2 qup2_se7",
                "gpio9 reg1 gpio",
                "gpio9 reg2 gpio",
                "gpio10 serial@1 qup2_se7",
                "gpio10 serial@2 qup2_se7",
                "gpio2 pm@5 normal",
                "sdcard_clk_c mmc@3 sdcard",
                "sdcard_d0_c mmc@3 sdcard",
                "lcd_te_py2 panel@4 displaya",
            ]
        );
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs
            .iter()
            .map(|(a, b)| (a.pin.to_string(), b.who()))
            .collect();
        assert_eq!(
            found,
            [("gpio2".into(), "serial@2"), ("gpio10".into(), "serial@2")]
        );
        assert!(undecoded(&doc).is_empty());
    }

    /// Rockchip cells as bank, pin and mux, named as the kernel names the pin, the function
    /// the node above the configuration and mux 0 GPIO; a bank's lines are its pins, the bank
    /// by its alias, else by its place. A GPIO line on a pin another device muxes is no
    /// conflict on a controller that is not strict; a fixed clock's pinctrl never applies.
    #[test]
    fn kernel_rockchip_pins() {
        let src = r#"/ { aliases { gpio1 = &gpio1; };
            pinctrl: pinctrl { compatible = "rockchip,rk3568-pinctrl";
                gpio1: gpio@fe740000 { gpio-controller; #gpio-cells = <2>; };
                gpio0: gpio@fdd60000 { gpio-controller; #gpio-cells = <2>; };
                pcfg: pcfg-pull-none { bias-disable; };
                uart2 { uart2_xfer: uart2m0-xfer {
                    rockchip,pins = <0 24 1 &pcfg>, <0 25 1 &pcfg>; }; };
                keys { key_pin: key-pin { rockchip,pins = <1 3 0 &pcfg>; }; };
                clk { clk32k: clk32k-out0 { rockchip,pins = <0 8 2 &pcfg>; }; }; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&uart2_xfer>; };
            serial@2 { pinctrl-names = "default"; pinctrl-0 = <&uart2_xfer>; };
            xin32k { compatible = "fixed-clock"; pinctrl-names = "default"; pinctrl-0 = <&clk32k>; };
            sound { pinctrl-names = "default"; pinctrl-0 = <&clk32k>; };
            keys { compatible = "gpio-keys"; key { gpios = <&gpio1 3 0>;
                pinctrl-names = "default"; pinctrl-0 = <&key_pin>; }; };
            leds { compatible = "gpio-leds"; led { gpios = <&gpio0 24 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "gpio0-8 xin32k clk",
                "gpio0-8 sound clk",
                "gpio0-24 serial@1 uart2",
                "gpio0-24 serial@2 uart2",
                "gpio0-24 led gpios",
                "gpio0-25 serial@1 uart2",
                "gpio0-25 serial@2 uart2",
                "gpio1-3 key gpios",
                "gpio1-3 key GPIO",
            ]
        );
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs
            .iter()
            .map(|(a, b)| (a.pin.to_string(), b.who()))
            .collect();
        let two = |p: &str| (p.to_string(), "serial@2");
        assert_eq!(found, [two("gpio0-24"), two("gpio0-25")]);
        assert!(undecoded(&doc).is_empty());
    }

    /// Samsung pins by name, each muxed to the function named after its node, 0 and 1 GPIO; a
    /// node with no function only sets its pins up. A bank's lines are its pins, the bank by its
    /// node's name.
    #[test]
    fn kernel_samsung_pins() {
        let src = r#"/ { pinctrl: pinctrl@13400000 { compatible = "samsung,exynos5420-pinctrl";
                gpa0: gpa0-gpio-bank { gpio-controller; #gpio-cells = <2>; };
                gpx0: gpx0 { gpio-controller; #gpio-cells = <2>; };
                i2c2_bus: i2c2-bus-pins { samsung,pins = "gpa0-6", "gpa0-7";
                    samsung,pin-function = <3>; };
                key: power-key-pins { samsung,pins = "gpx0-3"; samsung,pin-function = <0>; };
                pull: pull-pins { samsung,pins = "gpa0-7"; samsung,pin-pud = <0>; }; };
            i2c@12c80000 { pinctrl-names = "default"; pinctrl-0 = <&i2c2_bus &pull>; };
            keys { compatible = "gpio-keys"; pinctrl-names = "default"; pinctrl-0 = <&key>;
                power { gpios = <&gpx0 3 0>; }; };
            leds { compatible = "gpio-leds"; led { gpios = <&gpa0 6 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "gpa0-6 i2c@12c80000 i2c2-bus-pins",
                "gpa0-6 led gpios",
                "gpa0-7 i2c@12c80000 i2c2-bus-pins",
                "gpx0-3 keys GPIO",
                "gpx0-3 power gpios",
            ]
        );
        assert!(crate::conflict::conflicts(&doc, &all).is_empty());
        assert!(undecoded(&doc).is_empty());
    }

    /// BCM2835 pins by number with one function for all or one each, and by name in the
    /// generic properties; the controller's lines are the same pins.
    #[test]
    fn kernel_bcm2835_pins() {
        let src = r#"/ { soc { gpio: gpio@7e200000 { compatible = "brcm,bcm2711-gpio";
                gpio-controller; #gpio-cells = <2>;
                uart0_pins: uart0-pins { brcm,pins = <30 31>; brcm,function = <7>; };
                mixed: mixed { brcm,pins = <4 5>; brcm,function = <4 1>; };
                i2c1_pins: i2c1 { pins = "gpio2", "gpio3"; function = "alt0"; }; }; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&uart0_pins>; };
            clk@2 { pinctrl-names = "default"; pinctrl-0 = <&mixed>; };
            i2c@3 { pinctrl-names = "default"; pinctrl-0 = <&i2c1_pins>; };
            leds { compatible = "gpio-leds"; led { gpios = <&gpio 42 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "gpio2 i2c@3 alt0",
                "gpio3 i2c@3 alt0",
                "gpio4 clk@2 alt0",
                "gpio5 clk@2 GPIO",
                "gpio30 serial@1 alt3",
                "gpio31 serial@1 alt3",
                "gpio42 led gpios",
            ]
        );
        assert!(undecoded(&doc).is_empty());
    }

    /// AT91 cells as bank, pin and mux, the bank by its alias, the function the node above
    /// the configuration; PIO4 cells as pin number and function. Their GPIO lines are the same
    /// pins, and two requests of one line conflict also where a node's pinctrl sets the pin up.
    #[test]
    fn kernel_atmel_pins() {
        let src = r#"/ { aliases { gpio0 = &pioA; gpio4 = &pioE; };
            pinctrl@fffff200 { compatible = "atmel,sama5d3-pinctrl";
                pioA: gpio@fffff200 { gpio-controller; #gpio-cells = <2>; };
                pioE: gpio@fffffa00 { gpio-controller; #gpio-cells = <2>; };
                usart0 { usart0_pins: usart0-0 { atmel,pins = <0 17 1 0>, <0 18 1 0>; }; };
                cam { reset: reset-0 { atmel,pins = <4 24 0 0>; }; }; };
            pioB: pinctrl@fc038000 { compatible = "atmel,sama5d2-pinctrl"; gpio-controller;
                #gpio-cells = <2>;
                uart1_pins: uart1 { pinmux = <0x10037>, <0x10038>; }; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&usart0_pins>; };
            serial@2 { pinctrl-names = "default"; pinctrl-0 = <&uart1_pins>; };
            camera { pinctrl-names = "default"; pinctrl-0 = <&reset>;
                reset-gpios = <&pioE 24 0>; };
            leds { compatible = "gpio-leds"; a { gpios = <&pioE 24 0>; };
                b { gpios = <&pioB 33 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "pioA17 serial@1 usart0",
                "pioA18 serial@1 usart0",
                "pioE24 camera GPIO",
                "pioE24 camera reset-gpios",
                "pioE24 a gpios",
                "PB1 b gpios",
                "PB23 serial@2 A",
                "PB24 serial@2 A",
            ]
        );
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs.iter().map(|(a, b)| (a.what(), b.who())).collect();
        assert_eq!(found, [("reset-gpios", "a")]);
        assert!(undecoded(&doc).is_empty());
    }

    /// pinctrl-single pins by register offset, one register a pin, or with bit-per-mux one
    /// field of the function mask a pin, none where the mask covers it in part; the function is
    /// the node. A line in a gpio-ranges entry is the pin it names; two devices that mux a pin
    /// conflict.
    #[test]
    fn kernel_pinctrl_single_pins() {
        let src = r#"/ {
            pmx: pinmux@44e10800 { compatible = "pinctrl-single"; #pinctrl-cells = <2>;
                pinctrl-single,register-width = <32>; pinctrl-single,function-mask = <0x7f>;
                uart1_pins: uart1-pins { pinctrl-single,pins = <0x178 0x30 0>, <0x180 0x30 0>; };
                dcan_pins: dcan0-pins { pinctrl-single,pins = <0x178 0x20 2>; }; };
            core: pinmux@14120 { compatible = "pinctrl-single"; #pinctrl-cells = <2>;
                pinctrl-single,bit-per-mux; pinctrl-single,register-width = <32>;
                pinctrl-single,function-mask = <0xf>;
                rts: serial0-rtscts-pins { pinctrl-single,bits = <0x0c 0x22000000 0xff000000>; };
                part: part-pins { pinctrl-single,bits = <0x10 0x2 0xf3>; }; };
            gpio0: gpio@44e07000 { gpio-controller; #gpio-cells = <2>;
                gpio-ranges = <&pmx 0 82 8>, <&pmx 8 52 4>; };
            serial@1 { pinctrl-names = "default"; pinctrl-0 = <&uart1_pins>; };
            can@2 { pinctrl-names = "default"; pinctrl-0 = <&dcan_pins>; };
            serial@3 { pinctrl-names = "default"; pinctrl-0 = <&rts &part>; };
            leds { compatible = "gpio-leds"; a { gpios = <&gpio0 3 0>; };
                b { gpios = <&gpio0 9 0>; }; c { gpios = <&gpio0 20 0>; }; }; };"#;
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, true, Some(false));
        let shown: Vec<String> = all.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "gpio0 20 c gpios",
                "PIN53 b gpios",
                "PIN85 a gpios",
                "PIN94 serial@1 uart1-pins",
                "PIN94 can@2 dcan0-pins",
                "PIN96 serial@1 uart1-pins",
                "PIN30 serial@3 serial0-rtscts-pins",
                "PIN31 serial@3 serial0-rtscts-pins",
                "PIN33 serial@3 part-pins",
            ]
        );
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs
            .iter()
            .map(|(a, b)| (a.pin.to_string(), b.who()))
            .collect();
        assert_eq!(found, [("PIN94".to_string(), "can@2")]);
        assert!(undecoded(&doc).is_empty());
    }

    /// Kinetis ports by letter, MCX ports by number, as their GPIO labels count them; the pins
    /// of a GPIO controller are those of the port it points at.
    #[test]
    fn kinetis_and_mcx_pins() {
        let tree = |gpio: &str| {
            format!(
                r#"/ {{ soc {{ #address-cells = <1>; #size-cells = <1>; ranges;
                    porta: pinmux@40049000 {{ reg = <0x40049000 0xd0>; }};
                    portb: pinmux@4004a000 {{ reg = <0x4004a000 0xd0>; }};
                    {gpio}: gpio@400ff040 {{ gpio-controller; #gpio-cells = <2>;
                        nxp,kinetis-port = <&portb>; }};
                    uart0: serial@4006a000 {{ pinctrl-0 = <&uart0_default>; pinctrl-names = "default"; }};
                }};
                leds {{ compatible = "gpio-leds"; led: led {{ gpios = <&{gpio} 17 0>; }}; }};
                pinctrl {{ compatible = "nxp,port-pinctrl";
                    uart0_default: uart0_default {{ group0 {{ pinmux = <0x14400300>, <0x14000300>; }}; }};
                }}; }};"#
            )
        };
        assert_eq!(
            shown(&tree("gpiob"), "<UART0_TX_PTB17>, <UART0_RX_PTB16>"),
            ["PTB16 uart0 RX", "PTB17 uart0 TX", "PTB17 led gpios"]
        );
        assert_eq!(
            shown(&tree("gpio1"), "<LPUART0_TXD_P1_17>, <LPUART0_RXD_P1_16>"),
            ["P1_16 uart0 RXD", "P1_17 uart0 TXD", "P1_17 led gpios"]
        );
        // A macro that spells another pin gives no function, nor do cells not written one each.
        let other = [
            "PTB16 uart0 pinctrl-0",
            "PTB17 uart0 pinctrl-0",
            "PTB17 led gpios",
        ];
        assert_eq!(
            shown(&tree("gpiob"), "<UART0_TX_PTB7>, <UART0_RX_PTB6>"),
            other
        );
        assert_eq!(
            shown(&tree("gpiob"), "<KINETIS_MUX('B', 17, 3)>, <X>"),
            other
        );
    }

    /// An i.MX pad is one pin whether a GPIO line or a pinctrl group selects it, named by the
    /// GPIO function node that gives its line; a line the port skips keeps its number.
    #[test]
    fn imx_pads() {
        let src = r#"/ { soc {
            iomuxc: iomuxc@401f8000 { compatible = "nxp,imx-iomuxc";
                a: IOMUXC_GPIO_AD_B0_12_GPIO1_IO12 { pinmux = <0x401f80ec 5 0 0 0x401f82dc>; };
                b: IOMUXC_GPIO_AD_B0_12_LPUART1_TX { pinmux = <0x401f80ec 2 0 0 0x401f82dc>; };
                c: IOMUXC_SNVS_WAKEUP_GPIO5_IO00 { pinmux = <0x400a8000 5 0 0 0x400a8018>; };
                pinctrl { uart1_default: uart1_default { group0 { pinmux = <&b>; }; };
                    wake_default: wake_default { group0 { pinmux = <&c>; }; }; };
            };
            gpio1: gpio@401b8000 { gpio-controller; #gpio-cells = <2>; pinmux = <&c>, <&a>; };
            lpuart1: serial@40184000 { pinctrl-0 = <&uart1_default>; pinctrl-names = "default"; };
            wake: wake@400a8000 { pinctrl-0 = <&wake_default>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpio1 12 0>; }; };
        keys { compatible = "gpio-keys"; key: key { gpios = <&gpio1 0 0>; }; }; };"#;
        assert_eq!(
            shown(src, ""),
            [
                "GPIO_AD_B0_12 lpuart1 TX",
                "GPIO_AD_B0_12 led gpios",
                "WAKEUP wake GPIO",
                "WAKEUP key gpios"
            ]
        );
        // A state that makes the pad a GPIO sets it up for the key; the LED takes lpuart1's pad.
        let doc = parse(src);
        let all = crate::conflict::claims(&doc, &HashMap::new(), &|_| None, false, Some(false));
        let pairs = crate::conflict::conflicts(&doc, &all);
        let found: Vec<_> = pairs.iter().map(|(a, b)| (a.who(), b.who())).collect();
        assert_eq!(found, [("lpuart1", "led")]);
    }

    /// LPC IOCON offsets count port * 32 + pin; the GPIO port's reg is its number.
    #[test]
    fn lpc_pins() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            iocon@1000 { compatible = "nxp,lpc-iocon";
                pinctrl { compatible = "nxp,lpc-iocon-pinctrl";
                    flexcomm0_usart: flexcomm0_usart {
                        group0 { pinmux = <0x1e00001>, <0x1d00001>; }; }; }; };
            gpio { #address-cells = <1>; #size-cells = <0>;
                gpio1: gpio@1 { compatible = "nxp,lpc-gpio-port"; reg = <1>; gpio-controller;
                    #gpio-cells = <2>; }; };
            flexcomm0: serial@86000 { pinctrl-0 = <&flexcomm0_usart>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpio1 4 0>; }; }; };"#;
        assert_eq!(
            shown(
                src,
                "<FC0_TXD_SCL_MISO_WS_PIO0_30>, <FC0_RXD_SDA_MOSI_DATA_PIO0_29>"
            ),
            [
                "PIO0_29 flexcomm0 RXD_SDA_MOSI_DATA",
                "PIO0_30 flexcomm0 TXD_SCL_MISO_WS",
                "PIO1_4 led gpios"
            ]
        );
    }

    /// SAM ports by address step under the pin controller, as STM32 ones; names start with the
    /// pin.
    #[test]
    fn sam_pins() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            pinctrl@400e0e00 { compatible = "atmel,sam-pinctrl"; ranges;
                #address-cells = <1>; #size-cells = <1>;
                pioa: gpio@400e0e00 { reg = <0x400e0e00 0x190>; gpio-controller; #gpio-cells = <2>; };
                piob: gpio@400e1000 { reg = <0x400e1000 0x190>; gpio-controller; #gpio-cells = <2>; };
                can0_default: can0_default { group1 { pinmux = <0x231>, <0x221>; }; };
            };
            can0: can@40030000 { pinctrl-0 = <&can0_default>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&piob 3 0>; }; }; };"#;
        assert_eq!(
            shown(src, "<PB3A_CAN0_RX>, <PB2A_CAN0_TX>"),
            ["PB2 can0 TX", "PB3 can0 RX", "PB3 led gpios"]
        );
    }

    /// Infineon ports by address step under the pin controller, missing ports skipped; the
    /// configuration node names the function.
    #[test]
    fn infineon_pins() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            pinctrl@40300000 { compatible = "infineon,pinctrl"; #address-cells = <1>;
                #size-cells = <1>; ranges;
                gpio_prt0: gpio@40310000 { reg = <0x40310000 0x80>; gpio-controller; #gpio-cells = <2>; };
                gpio_prt1: gpio@40310080 { reg = <0x40310080 0x80>; gpio-controller; #gpio-cells = <2>; };
                gpio_prt6: gpio@40310300 { reg = <0x40310300 0x80>; gpio-controller; #gpio-cells = <2>; };
                p6_0_scb3_i2c_scl: p6_0_scb3_i2c_scl { pinmux = <0x130006>; };
            };
            i2c3: i2c@40630000 { pinctrl-0 = <&p6_0_scb3_i2c_scl>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpio_prt6 0 0>; }; }; };"#;
        assert_eq!(shown(src, ""), ["P6.0 i2c3 I2C_SCL", "P6.0 led gpios"]);
    }

    /// Silicon Labs ports by address step under the GPIO node, cells in `pins`; an analog bus
    /// cell has no pin.
    #[test]
    fn silabs_pins() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            gpio@5003c000 { compatible = "silabs,gpio"; reg = <0x5003c000 0x4000>; ranges;
                #address-cells = <1>; #size-cells = <1>;
                gpioa: gpio@5003c030 { reg = <0x5003c030 0x30>; gpio-controller; #gpio-cells = <2>; };
                gpiob: gpio@5003c060 { reg = <0x5003c060 0x30>; gpio-controller; #gpio-cells = <2>; };
                gpioc: gpio@5003c090 { reg = <0x5003c090 0x30>; gpio-controller; #gpio-cells = <2>; };
            };
            pin-controller@5003c440 { compatible = "silabs,dbus-pinctrl";
                eusart1_default: eusart1_default { group0 { pins = <0x21580032>, <0x80000100>; }; };
            };
            eusart1: serial@500a0000 { pinctrl-0 = <&eusart1_default>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpioc 3 0>; }; }; };"#;
        assert_eq!(
            shown(src, "<EUSART1_TX_PC3>, <IADC0_ABUS>"),
            ["PC3 eusart1 TX", "PC3 led gpios"]
        );
    }

    /// STM32MP2's gpioz sits far above gpioa..gpiok under one pin controller: it is port Z, as
    /// its pinctrl cells say (STM32_PORTZ), not a port counted by the address step.
    #[test]
    fn stm32_port_z() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            pinctrl: pin-controller@44240000 { compatible = "st,stm32-pinctrl";
                #address-cells = <1>; #size-cells = <1>; ranges;
                gpioa: gpio@44240000 { reg = <0x44240000 0x400>; gpio-controller; #gpio-cells = <2>; };
                gpiob: gpio@44250000 { reg = <0x44250000 0x400>; gpio-controller; #gpio-cells = <2>; };
                gpioz: gpio@46200000 { reg = <0x46200000 0x400>; gpio-controller; #gpio-cells = <2>; };
                i3c4_scl_pz4: i3c4_scl_pz4 { pinmux = <12932>; };
            };
            i3c4: i3c@46190000 { pinctrl-0 = <&i3c4_scl_pz4>; pinctrl-names = "default"; };
        };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpioz 4 0>; }; }; };"#;
        let shown: Vec<String> = shown(src, "")
            .into_iter()
            .map(|s| s.split(' ').take(2).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(shown, ["PZ4 i3c4", "PZ4 led"]);
        let far = Pin {
            port: Port::Letter("P", 40),
            pin: 1,
        };
        assert!(
            far.to_string()
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.')
        );
    }

    /// ESP32 pins run on from one GPIO controller to the next, 32 each.
    #[test]
    fn esp32_pins() {
        let src = r#"/ { soc { #address-cells = <1>; #size-cells = <1>; ranges;
            gpio0: gpio@60004000 { compatible = "espressif,esp32-gpio"; reg = <0x60004000 0x800>;
                gpio-controller; #gpio-cells = <2>; };
            gpio1: gpio@60004800 { compatible = "espressif,esp32-gpio"; reg = <0x60004800 0x800>;
                gpio-controller; #gpio-cells = <2>; };
            uart0: uart@60000000 { pinctrl-0 = <&uart0_default>; pinctrl-names = "default"; };
        };
        pin-controller { compatible = "espressif,esp32-pinctrl";
            uart0_default: uart0_default { group1 { pinmux = <0x67feb>; }; }; };
        leds { compatible = "gpio-leds"; led: led { gpios = <&gpio1 11 0>; }; }; };"#;
        assert_eq!(
            shown(src, "<UART0_TX_GPIO43>"),
            ["GPIO43 uart0 TX", "GPIO43 led gpios"]
        );
    }

    /// One cell of each layout that a header example gives, as the pin it names.
    #[test]
    fn layouts() {
        let one = |ctl: &str, cell: u32| {
            let src = format!(
                r#"/ {{ ctl {{ compatible = "{ctl}"; c: c {{ g {{ pinmux = <{cell:#x}>; }}; }}; }};
                    n {{ pinctrl-0 = <&c>; pinctrl-names = "default"; }}; }};"#
            );
            shown(&src, "").concat()
        };
        for (ctl, cell, pin) in [
            // PA11C_SERCOM0_PAD3 on samd21.
            ("atmel,sam0-pinctrl", 0x22b0, "PA11 n pinctrl-0"),
            // PB12C_SERCOM4_PAD0 on pic32cx_sg41.
            ("microchip,port-g1-pinctrl", 0x22c1, "PB12 n pinctrl-0"),
            // MCHP_XEC_PINMUX(040, MCHP_AF1): GPIO040 is bank 1, pin 0.
            ("microchip,xec-pinctrl", 0x201, "GPIO040 n pinctrl-0"),
            // ADC_IN11_PC1 on gd32f350.
            ("gd,gd32-pinctrl-af", 0x1012, "PC1 n pinctrl-0"),
            // RV32M1_MUX('A', 22, 6).
            ("openisa,rv32m1-pinctrl", 0x5800600, "PTA22 n pinctrl-0"),
            // PB12MFP_UART0_RXD on m2l31ki.
            ("nuvoton,numaker-pinctrl", 0x1c000006, "PB12 n pinctrl-0"),
            // XMC4XXX_PINMUX_SET(5, 9, 3).
            ("infineon,xmc4xxx-pinctrl", 0x395, "P5.9 n pinctrl-0"),
            // MAX32_PINMUX(2, 8, AF1): i2c0a_scl_p2_8 on max32690.
            ("adi,max32-pinctrl", 0x821, "P2.8 n pinctrl-0"),
            // RP2XXX_PINMUX(0, UART).
            ("raspberrypi,pico-pinctrl", 0x2, "GPIO0 n pinctrl-0"),
            // tach1_gpio4e on kb1200.
            ("ene,kb1200-pinctrl", 0x4e, "GPIO4E n pinctrl-0"),
            // tacho0_gpio052 on rts5912.
            ("realtek,rts5912-pinctrl", 0x401a0, "GPIO052 n pinctrl-0"),
            // APOLLO4_PINMUX(5, 1).
            ("ambiq,apollo4-pinctrl", 0x51, "GPIO5 n pinctrl-0"),
            // BCM2711_PINMUX(14, 4).
            ("brcm,bcm2711-pinctrl", 0x40e, "GPIO14 n pinctrl-0"),
            // ALIF_PINMUX(1, 2, 3).
            ("alif,pinctrl", 0x53, "P1_2 n pinctrl-0"),
            // RA_PSEL(RA_PSEL_SCI_0, 4, 11) on ek_ra6m5.
            ("renesas,ra-pinctrl-pfs", 0x24b4, "P411 n pinctrl-0"),
            // RA_PSEL(RA_PSEL_USBHS, 11, 1) on ek_ra6m5: port 11 is B.
            ("renesas,ra-pinctrl-pfs", 0x341b, "PB01 n pinctrl-0"),
            // TI_CC32XX_PINMUX(55, 3).
            ("ti,cc32xx-pinctrl", 0x370003, "PIN_55 n pinctrl-0"),
        ] {
            assert_eq!(one(ctl, cell), pin, "{ctl}");
        }
    }

    /// The headers each layout cites still say what the layout reads; it fails, naming the
    /// line, when a Zephyr or HAL update moves a field. It also lists the pin controllers of
    /// Zephyr's dts/bindings/pinctrl that no layout reads: `cargo test pinmaps -- --nocapture`.
    /// The workspace is `DTECTIVE_WORKSPACE`, else `~/Work`.
    #[test]
    fn pinmaps() {
        let Some(pinctrl) = crate::workspace_dir("zephyr/dts/bindings/pinctrl") else {
            return;
        };
        let moved = moved(LAYOUTS, &crate::workspace().unwrap());
        let mut new = Vec::new();
        let dir = std::fs::read_dir(pinctrl).unwrap();
        for f in dir.flatten() {
            let text = std::fs::read_to_string(f.path()).unwrap_or_default();
            let c = text.lines().find_map(|l| l.strip_prefix("compatible:"));
            let c = c
                .map(|c| c.trim().trim_matches('"').to_string())
                .unwrap_or_default();
            // i.MX configurations point at pads, whatever their controller (see iomuxc).
            let imx = c.starts_with("nxp,imx") || c.starts_with("nxp,mcux-rt");
            if !(c.is_empty() || imx || LAYOUTS.iter().any(|l| l.ctl == c)) {
                new.push(c);
            }
        }
        new.sort();
        eprintln!("pin controllers no layout reads:\n  {}", new.join("\n  "));
        assert!(
            moved.is_empty(),
            "headers no longer say:\n{}",
            moved.join("\n")
        );
    }

    /// The lines of `rows`' headers under `dir` that the headers no longer say.
    fn moved(rows: &[Layout], dir: &Path) -> Vec<String> {
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        let flat = |s: &str| {
            s.replace('\\', " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut moved = Vec::new();
        for l in rows {
            let text = flat(&read(l.header));
            let gone = l.says.iter().filter(|s| !text.contains(&flat(s)));
            moved.extend(gone.map(|s| format!("{} in {}: {s}", l.ctl, l.header)));
        }
        moved
    }

    /// As [`pinmaps`] for the kernel rows, against the kernel source of the test build
    /// (`DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`): their header still says
    /// what they read, and they are the STM32 pin controllers that drivers/pinctrl/stm32 matches.
    #[test]
    fn kernel_pinmaps() {
        let Some(build) = crate::kernel::linux_build() else {
            return;
        };
        let source = crate::kernel::at(&build).unwrap().source;
        let moved = moved(KERNEL, &source);
        assert!(
            moved.is_empty(),
            "headers no longer say:\n{}",
            moved.join("\n")
        );
        let matched = Regex::new(r#"\.compatible = "(st,stm32[^"]*-pinctrl)""#).unwrap();
        let dir = std::fs::read_dir(source.join("drivers/pinctrl/stm32")).unwrap();
        let mut found: Vec<String> = (dir.flatten())
            .flat_map(|f| {
                let text = std::fs::read_to_string(f.path()).unwrap_or_default();
                let c: Vec<String> = matched.captures_iter(&text).map(|c| c[1].into()).collect();
                c
            })
            .collect();
        found.sort();
        let mut rows: Vec<&str> = KERNEL.iter().map(|l| l.ctl).collect();
        rows.sort();
        assert_eq!(found, rows);
    }

    /// The function names come from Zephyr's nrf-pinctrl.h.
    #[test]
    fn nordic_function_names() {
        let Some((ws, _)) = crate::big_build("nrf54h20dk-all") else {
            return;
        };
        let names = nrf_functions(&ws.join("zephyr"));
        assert_eq!((names[&0].as_str(), names[&11].as_str()), ("TX", "SCL"));
        assert!(names.len() > 50, "{names:?}");
    }
}
