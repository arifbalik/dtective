# Pin maps

This page explains how dtective decodes pins, how to check the decoding against Zephyr's and the kernel's headers, and
how to add a vendor. The code lives in `src/pin.rs`.

dtective names the pins a build's nodes claim, for the Board view, `dtective pins` and the conflict check:

![The output of dtective pins: the count of pins and conflicts, each conflicting pin with its users and the lines that claim it, then the first rows of all pins](media/cli-pins.png)

A GPIO property names a controller and a line, and a pinctrl state points at configuration nodes whose cells encode a
pin in the vendor's own layout. Both have to end up as the same pin:

```mermaid
flowchart LR
    gpio["GPIO property<br>gpioa, line 5"] --> port["port of the controller<br>BLOCKS or Map::new"]
    cell["pinctrl cell<br>STM32_PINMUX('A', 5, AF5)"] --> layout["port and pin fields<br>LAYOUTS row"]
    port --> pin(["PA5"])
    layout --> pin
    pin --> uses["Board view · dtective pins · conflict check"]
```

The pin is spelled as the vendor spells it:

| Spelling | Example |
|----------|---------|
| Port by letter | `PA5` on STM32, `PTA5` on Kinetis |
| Port by number | `P0.5` on Nordic, `P0_5` on MCX |
| Row of pins after a prefix | `GPIO43` on ESP32 |
| Pad with a name of its own | `GPIO_AD_B0_12` on i.MX |

Other vendors spell pins as `PIO0_5` or `P6.0`.

## How decoding works

Each pin controller has a row in `LAYOUTS`, which names:

- the compatible of the node above the pinctrl configurations,
- the shift and mask of the port field and of the pin field in a cell,
- the cells that name no pin,
- how the vendor names a port and pin,
- where macro or node names spell the pin.

dtective reads the `pinmux`, `pins` or `psels` cells of a configuration and of its groups through its controller's row.

### GPIO ports

A GPIO controller gets its port from `BLOCKS` when the controllers sit one register block apart from port 0 up, under a
node with a listed compatible or with that compatible themselves. The step between the two lowest addresses numbers
them.

A few vendors tie ports by other means, and `Map::new` handles those:

| Vendor | How the port is found |
|--------|-----------------------|
| Kinetis, RV32M1 | The controller points at its port node. |
| Nordic, Renesas RA | The controller has a `port` property. |
| LPC | The number is in `reg`. |
| i.MX | `pinmux` lists the pad of each line. |

### Read at run time

Function names come from the user's own tree: on Nordic from `nrf-pinctrl.h` in the build's Zephyr tree, elsewhere from
the macro each cell is written as in its pinctrl file, such as `UART0_TX_PTB17`, or from the configuration node's name,
such as `uart4_tx_pd6`.

### Why the layouts stay in Rust

Headers write the field layouts in many forms, from plain `_POS` and `_MSK` defines to whole expressions inside a macro
such as `KINETIS_MUX`, and reading all of them would take a C expression evaluator. So each row cites its header and
the lines that hold the fields, and a test checks that the header still holds them.

## Kernel trees

The kernel packs its pinctrl cells differently from Zephyr, so dtective reads a kernel tree with rows of its own,
`KERNEL` in `src/pin.rs`, and never with the Zephyr rows in `LAYOUTS`. What was opened picks the table: a `.dtb` in a
kernel build, a blob alone or a live tree reads as a kernel tree, and a Zephyr build or a source file as a Zephyr one.

On a live tree dtective also reads what the kernel says holds each pin: the `pinmux-pins` file of every pin controller
under `/sys/kernel/debug/pinctrl`, and `/sys/kernel/debug/gpio` for the GPIO lines a consumer requested. A pin is tied
to the tree's claims by its pin controller's node and its name, and a GPIO line by its controller's node and its line,
so no vendor needs a table of its own. Where the tree names pins and groups by string, a muxed pin is tied instead by
the group of its mux setting, which debugfs prints after the function. A pin the tree gives to an enabled node is marked
○ when nothing holds it. A pin is marked ▲ when the kernel holds it for a device whose default state does not set it, or
for a GPIO consumer while no node claims it. dtective cannot read the tree's claims on a pin controller whose cells it
does not decode, so that controller's pins show by the kernel's name and get no mark. Some GPIO drivers, Qualcomm's and
Marvell's among them, print their lines in a format of their own. dtective cannot tell what holds a line of such a chip,
so its pins show as not known, with no mark. When debugfs cannot be read, the Pins part shows the tree's claims and a
line under its heading says so.

On kernel trees dtective decodes the STM32, Rockchip, Samsung, BCM2835, Atmel and pinctrl-single pin controllers, and
every controller whose configurations name pins or groups by string. The kernel's `STM32_PINMUX` in
`include/dt-bindings/pinctrl/stm32-pinfunc.h` puts `PIN_NO(port, line)`, port * 16 + line, above an eight bit mode,
while Zephyr's macro gives port and line fields of their own. The mode names the pin's function, such as `AF8`, `GPIO`
or `ANALOG`. A GPIO bank takes its port as `pinctrl-stm32.c` does, from the first pin of its first `gpio-ranges` entry
divided by 16, and else from its `st,bank-name`.

The string form uses the kernel's generic `pins`, `groups` and `function` properties, or the same names with an
`nvidia,`, `marvell,`, `st,` or `allwinner,` prefix. Each pin or group it names becomes a row under the kernel's name,
with the `function` string as its function. A group is one row and gets no pins of its own. A node that names pins
without a function only sets them up and claims nothing, as in the kernel. The other vendors give the pin in cells, and
dtective names it as the kernel does: `gpio0-24` on Rockchip, `gpa0-6` on Samsung, `gpio14` on BCM2835, `pioA17` on
AT91, `PB23` on the PIO4 controllers of SAMA5D2 and SAMA7, and `PIN94` on pinctrl-single, which numbers its pins by
register offset. The function is the node above the configuration on Rockchip and AT91, the node that holds the cells on
Samsung and pinctrl-single, `alt0` to `alt5` on BCM2835 and `A` to `G` on PIO4. Where the cells pick the GPIO mux, it is
`GPIO`. The GPIO lines of these controllers are the same pins, so a pinctrl claim and a GPIO line on one pin meet in the
conflict check. As their drivers do, dtective finds a Rockchip bank by its `gpio` alias or else by its place among the
banks, an AT91 bank by its alias, and a Samsung bank by its node's name. A BCM2835 or PIO4 controller is its own GPIO
controller, and a GPIO controller whose `gpio-ranges` points at a pinctrl-single controller takes its pins from that
range. On a `.dtb` alone or a live tree, where that reference is only a number, dtective does not follow it.

Lines of other GPIO controllers keep the controller's name, such as `gpio1 5`. A controller with three GPIO cells names
a line by every cell but the flags, so Allwinner's bank 1, pin 5 is `pio 1 5`. The kernel also reads the older `gpio`
and `-gpio` properties, and dtective counts them too.

Other vendors' pinctrl is not decoded yet. Each pin controller whose configurations a default state selects gets one
line under the Pins heading and in `dtective pins`, such as `iomuxc not decoded yet: GPIO only`, and with `--json` the
line goes to standard error.

Only the default pinctrl state claims pins on a kernel tree: sleep, idle and other states are left out. Disabled nodes
still show their pins, dimmed, and stay out of conflicts, as on Zephyr. A node's pinctrl and GPIO on the same pin are
not a conflict either, and neither is a GPIO line the kernel shares: a line that regulators and a few other drivers
request as shared, a line two nodes of one device name, such as peer USB hubs or an SDIO card and its host's power
sequence, and, when the kernel's configuration has `CONFIG_GPIO_SHARED`, any line of a two-cell controller that two
nodes name, as long as both are keys or neither is. Two devices may also mux one pin to a GPIO function that the
Qualcomm TLMM and BCM2712 drivers let them share. On the Rockchip, Samsung, BCM2835, Atmel and pinctrl-single
controllers, which are not strict, a GPIO consumer may request a pin that another device muxed. A fixed clock's pinctrl
state never counts: the kernel sets the clock up at boot, and no device of its node selects the state. The kernel
refuses the rest, so dtective reports it as an error, or as a warning when only `CONFIG_GPIO_SHARED` would share the
line and the tree has no kernel configuration, as with a `.dtb` alone. On Zephyr the driver that sets a pin up last
takes it, while the kernel refuses a second request for a pin, so a conflict on a kernel tree says that.

## Checking the headers

```sh
cargo test pinmaps -- --nocapture
```

The test reads every row's header from the west workspace (`DTECTIVE_WORKSPACE`, else `~/Work`) and fails when a line
it cites is gone, naming the controller, the header and the line. It runs with every `cargo test` too, and skips
without a workspace. It also prints the compatibles in Zephyr's `dts/bindings/pinctrl` that no row reads: the vendors
still to add, and helper nodes such as GPIO port and pin function nodes.

Run it after updating Zephyr or a HAL module. A failure means a layout changed: read the new header, then fix the row
and the lines it cites.

The same test checks the kernel rows against the source of a kernel build, from `DTECTIVE_LINUX_BUILD`, else
`~/Work/linux-build/arm-multi_v7`, and skips without one. It fails when a line a kernel row cites is gone from
`stm32-pinfunc.h`, or when the STM32 pin controllers that `drivers/pinctrl/stm32` matches differ from the kernel rows.

## Adding a vendor

1. Find the compatible of the node above the pinctrl configurations in a build's `zephyr.dts`, and the header that
   defines the macros the board's pinctrl file uses.
2. Add a `Layout` row with these fields:

   | Field | Content |
   |-------|---------|
   | port and pin fields | As the header defines them. |
   | `skip` | Cells that name no pin. |
   | `name` | The vendor's spelling. |
   | `spelled` | Where names spell the pin. |
   | `header` and `says` | The header's path relative to the workspace, and the lines that hold the fields. |

3. If the GPIO ports sit one register block apart, add a `BLOCKS` row so that GPIO lines land on the same pins.
   Otherwise their lines keep the controller's name, and pinctrl pins and GPIO lines on one pin do not meet in the
   conflict check.
4. Add a cell from the header's examples to the `layouts` test, and check a real build:

   ```sh
   dtective pins --build <dir>
   ```

5. Run the wide test (`tests/wide/README.md`) and review the new conflicts before updating `expected-summary.txt`.

## Not decoded

Some controllers stay without a row because their cells do not hold a pin that dtective can read reliably:

| Controller | Why |
|------------|-----|
| LPC11U6x and RT7xx IOCON | The register offsets follow the SoC's register map rather than port and pin. |
| NPCX | The configurations point at alternate function bits rather than pins. |
| ITE IT8xxx2 | The cells point at a per-port function node by phandle. |
| MSPM0 | The cells hold an IOMUX register index that only the datasheet maps to a pin. |
| RW612 (`nxp,mci-io-mux`) | The cells pack register masks rather than a pin. |
| TI CC13xx and CC26xx | `pinmux` holds two cells per pin. |
| MPS2 and MPS3 | The cells name expansion header pins that the tree does not tie to GPIO lines. |

The rest of the list the check prints has not been looked at yet.

On kernel trees these stay not decoded:

| Controller | Why |
|------------|-----|
| i.MX IOMUXC (`fsl,pins`) | The cells give the offset of the pad's mux register. The pad's name, such as `MX6Q_PAD_SD2_DAT1`, and whether the mux and config registers are one come from the SoC's driver in C, which the tree does not carry. |

The other kernel controllers that get the not-decoded line, MediaTek's and Apple's among them, have not been looked at
yet.
