<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/logo-dark.gif">
  <source media="(prefers-color-scheme: light)" srcset="docs/media/logo-light.gif">
  <img width="100%" src="docs/media/logo-light.gif" alt="The dtective logo, two pairs of braces round an orange dot with legs that end in pads in dithered pixels; the dot turns in turn into a CPU, a memory module, a thermometer, an LED, a clock and a bolt. Beside it the name dtective, and under the name: browse and debug devicetrees">
</picture>

Trace any devicetree node through its .dtsi, .dts and overlays, and see its binding, DT helper macros, Kconfig chain,
driver and context.<br>
Get insight into cryptic compiler, linker and dtc error messages, down to the node, the source line and the fix.

[![Release](https://img.shields.io/github/v/release/arifbalik/dtective?logo=github)](https://github.com/arifbalik/dtective/releases/latest)
[![crates.io](https://img.shields.io/crates/v/dtective?logo=rust)](https://crates.io/crates/dtective)
[![PyPI](https://img.shields.io/pypi/v/dtective?logo=pypi)](https://pypi.org/project/dtective/)
[![Open VSX](https://img.shields.io/open-vsx/v/arifbalik/dtective?logo=vscodium)](https://open-vsx.org/extension/arifbalik/dtective)
[![Homebrew](https://img.shields.io/github/v/release/arifbalik/dtective?label=homebrew&logo=homebrew)](https://github.com/arifbalik/homebrew-tap)
[![Scoop](https://img.shields.io/scoop/v/dtective?bucket=https://github.com/arifbalik/scoop-bucket)](https://github.com/arifbalik/scoop-bucket)
[![Container](https://img.shields.io/github/v/release/arifbalik/dtective?label=ghcr.io&logo=docker)](https://github.com/arifbalik/dtective/pkgs/container/dtective)
[![CI](https://github.com/arifbalik/dtective/actions/workflows/ci.yml/badge.svg)](https://github.com/arifbalik/dtective/actions/workflows/ci.yml)
[![Licence: Apache-2.0](https://img.shields.io/badge/licence-Apache--2.0-blue)](LICENSE)

![dtective opening a 781-node i.MX RT1170 build, finding a UART, its macros, a Kconfig chain, the pin grid and the Problems panel](docs/media/hero.gif)

</div>

## At a glance

### In the terminal

![The Files block of a TSC node written by the SoC, the board and a test overlay, with the values the overlay changed](docs/media/files.png)

Run `dtective` in a build directory and pick a node. The SoC, the board and a test overlay each write this TSC node,
and Files shows what each one changed. Other blocks show the binding, the macros, the Kconfig chain, the driver and
what uses the node.

### In west build

![A west build that fails on an undeclared __device_dts_ord_59: gcc's error, then dtective naming the disabled uart4 behind it, the overlay line that disables it and the fix](docs/media/west-build.png)

With dtective as a module of your west workspace, a failed build prints the node behind the error, why it has no
device and the line to change, under the compiler's message.

### In your editor

![VS Code hovering DEVICE_DT_GET(TSC_NODE): the node's status, driver, the three files that write it and its users](docs/media/editor.png)

The [VS Code extension](https://open-vsx.org/extension/arifbalik/dtective) and the
[Zed extension](docs/editors.md#zed) show problems, hovers and inlay hints from the last build. A hover on a node
macro in C shows where the node comes from and what uses it.

### In CI

```yaml
- run: dtective problems --build build --format github
```

One step after the build puts each devicetree problem next to its line in a pull request.

## Install

On Linux and macOS:

```sh
curl -fsSL https://github.com/arifbalik/dtective/releases/latest/download/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://github.com/arifbalik/dtective/releases/latest/download/install.ps1 | iex
```

Both scripts download the latest release for your machine, check it against the release's `SHA256SUMS` and put it
on your `PATH`. With a Rust toolchain, `cargo install dtective` works on every system. The `dtc` checks also need
`dtc` on the `PATH`. [docs/install.md](docs/install.md) also covers building from source.

## Quick start

1. Build your application once, for example:

   ```sh
   west build -b mimxrt1170_evk/mimxrt1176/cm7 samples/subsys/shell/shell_module
   ```

2. Run dtective in the build directory, or in the application directory that holds `build/`:

   ```sh
   dtective
   ```

   ![The dtective screen with a numbered badge on each block](docs/media/screen.png)

   |   | Block | What it shows |
   |---|-------|---------------|
   | 1 | Nodes | The merged devicetree. `v` switches between the Tree, the Kind and the Board view. |
   | 2 | Sources | The selected node as each file writes it, then as the build merged it. |
   | 3 | Files | The node's binding and what each file changed. |
   | 4 | Kconfig | The node's driver and why it is built or not. |
   | 5 | Context | What uses the node: sources, objects, CMake, tests and other nodes. |
   | 6 | Footer | The keys. `?` lists all of them and Ctrl-P runs any action by name. |

3. Type `/` and part of a name to find a node, and press Enter to move to its text.

   <img src="docs/media/find.png" width="320" alt="The Nodes block filtered to the nodes that match uart">

4. Press `e` to open your editor at the line under the cursor. When you save and rebuild, dtective reads the build
   again.

`dtective <dir>` opens another build or application directory, and a sysbuild build opens its default image.
`dtective <file>` opens a single devicetree file without build information, and `--log <file>` adds a build log
whose devicetree errors dtective explains. `dtective <dtb>` opens a Linux kernel's devicetree, see
[Linux kernel trees](#linux-kernel-trees).

## The TUI

Every block follows the node you select in the tree. [docs/usage.md](docs/usage.md) is the full reference.

### Sources

Sources shows the node as each file writes it, in build order, and then as the build merged it into `zephyr.dts`.
Below, the TSC node of an STM32U083 starts in the SoC's `.dtsi`, the board's `.dts` turns it on, and a test overlay
changes four of its values. The property under the cursor, `st,pulse-generator-prescaler`, is bold in every file
that writes it, so you can follow it from `<2>` on the board to `<128>` in the overlay and to the merged value.

The dim rows over the merged node and under the property are the macros that C code and CMake use to read them,
each with its value in this build. `y` copies the node's name for C or for devicetree source.

![The Sources block of the TSC node: the SoC dtsi, the board dts, the test overlay, then the merged node with its macros](docs/media/sources.png)

Files, the block under Sources, gives the same chain in short: what each file adds and changes, and which value is
in effect.

### Kconfig

The Kconfig block says why a node gets no device. It follows the driver's conditions down to the option that keeps
it off and names the line to add to `prj.conf`. Here the DAC driver is not built because nothing turns on `DAC`.

![The Kconfig block explaining why the driver of a DAC is not built](docs/media/kconfig.png)

### Context

The Context block lists what uses the node: its driver, the compiled objects and sources, the CMake calls and
linker script regions made from it, the address `west flash` takes from it, test filters, other images of a
sysbuild build and the nodes that reference it. `=` marks what the build data proves and `~` a match in the text.

![The Context block of lpuart1 with its driver, the objects that use it, its tests and the nodes it needs](docs/media/context.png)

### Board view

Press `v` twice to see the board instead of the tree: the memory map, the buses with their devices by address, a
grid of every pin the nodes claim with conflicts in red, and the roles that `/chosen` gives nodes. Each conflict row
names the two users of the pin.

![The Board view with the memory map, the buses, a pin grid with four conflicts and the chosen roles](docs/media/board.png)

### Problems

The Problems panel lists binding and reference errors, `dtc` messages, pin, register, interrupt and DMA conflicts,
overlay writes that do nothing, overlays the build did not read and devices that cannot be ready at boot. Each
problem names the line to fix, and `f` writes the fix into your overlay when dtective knows it exactly.

![The Problems panel with a pin conflict and the line that causes it](docs/media/problems.png)

### Colour palettes

dtective has three built-in colour palettes. `terminal`, the default, uses your terminal's 16 named colours, so it
follows your terminal theme. `quiet` keeps colour for nodes and problems only, and `contrast` uses the strongest
colours a dark terminal shows. Press `c` to switch between them.

<table>
<tr>
<td align="center"><img src="docs/media/palette-terminal.png" alt="dtective with the terminal palette"><br>terminal</td>
<td align="center"><img src="docs/media/palette-quiet.png" alt="dtective with the quiet palette"><br>quiet</td>
<td align="center"><img src="docs/media/palette-contrast.png" alt="dtective with the contrast palette"><br>contrast</td>
</tr>
</table>

Every colour role can be set in `config.toml`. These lines start from the quiet palette and recolour two roles:

```toml
[colors]
palette = "quiet"
memory = "#e0af68"
accent = "208"
```

[docs/configuration.md](docs/configuration.md#colors) lists every role.

## west build

When a build fails on a devicetree error, such as `'__device_dts_ord_59' undeclared`, dtective decodes it under the
compiler's message, checks it against the build and names the line to change, without another command.
[Add the module](docs/install.md#in-a-zephyr-workspace) to your `west.yml`, or pass it to one build:

```sh
west build -b stm32mp135f_dk app -- -DZEPHYR_EXTRA_MODULES=/path/to/dtective
```

Outside west, `dtective explain` decodes a saved build log, and `dtective --log <file>` opens it in the TUI.

## Editors

`dtective lsp` is a language server for VS Code, Zed and other editors. It runs next to dts-lsp and shows the last
build's problems, hovers and inlay hints in your devicetree files, and a hover on node macros such as
`DEVICE_DT_GET` or `DT_PROP` in C. When dtective knows a problem's fix exactly, a quick fix writes it into your
overlay. [docs/editors.md](docs/editors.md) covers how to set it up.

Below, the FRDM-KW41Z board file is open in VS Code. The Problems panel holds the build's two problems: an
accelerometer interrupt on a pin that `tpm0` also takes, and a SoC node with no binding in `nxp_kw41z.dtsi`. The inlay
hints give each node's status and driver, and the old value of each `status` line.

![VS Code with the FRDM-KW41Z board dts open: a pin conflict underlined at line 150, inlay hints with node status and driver, and the Problems panel with one error and one warning from dtective](docs/media/editor-problems.png)

## Command line and CI

dtective prints what its blocks show without the terminal interface, as text or as JSON with `--json`. Each command
reads the build in the current directory, or the one given with `--build`.

`--format html` and `--format svg` print the same coloured text as a web page or a picture, so
`dtective pins --format svg > pins.svg` gives a file to share. In the TUI, Save screen as HTML and Save screen as
SVG in the command palette save the screen the same way.

### node

`dtective node` prints one node as the blocks show it. `--prop` adds the macros of one property.

```sh
dtective node lpuart1 --prop current-speed
```

![The output of dtective node for lpuart1 with --prop current-speed: its path, its Files block and its Kconfig block](docs/media/cli-node.png)

### problems

`dtective problems` lists every problem of the Problems panel, with why it is a problem and the line to fix. It exits
with status 1 when a problem is an error.

```sh
dtective problems
```

<details>
<summary>Example output, cut to one binding problem and one conflict</summary>

![The output of dtective problems, cut to one binding problem and one pin conflict, each with why, fix and the line to fix](docs/media/cli-problems.png)

</details>

### diff

`dtective diff` prints what changed between two builds. It exits with status 1 when they differ, so it can gate a
pull request.

```sh
dtective diff build-main build-pr
```

![The output of dtective diff: a serial port whose speed changed and an SPI node turned on, and the two problems that change adds](docs/media/cli-diff.png)

### explain

`dtective explain` decodes the devicetree errors in a build log, from a file or from standard input, and checks each
one against the build.

```sh
dtective explain build.log
```

<details>
<summary>Example output, cut to the first error</summary>

![The output of dtective explain for an undeclared node label, decoded and checked against the build, with the fix](docs/media/cli-explain.png)

</details>

### board and pins

`dtective board` prints the memory map, the buses with their devices by address, and the roles that `/chosen` gives
nodes. `dtective pins` first counts the pins in use and the conflicts. It lists each pin that two enabled nodes set up,
with the lines that claim it, and then every pin the nodes claim, in port order, with its users.

```sh
dtective board
```

<details>
<summary>Example output of board, cut to the memory map and the buses</summary>

![The output of dtective board, cut to the memory map and the buses with their devices](docs/media/cli-board.png)

</details>

```sh
dtective pins
```

![The output of dtective pins: the count of pins and conflicts, each conflicting pin with its users and the lines that claim it, then the first rows of all pins](docs/media/cli-pins.png)

### find

`dtective find` prints the nodes that `/` finds in the tree, one per line with the reason: who claims a pin, which
device sits at an address, what is on a bus or who takes an interrupt. It exits with status 1 when it finds nothing, as
grep does.

```sh
dtective find PA13
dtective find irq 53
```

### In CI

A GitHub Actions job needs one step after the build:

```yaml
      - run: dtective problems --build build --format github
```

With `--format github` a pull request shows each problem next to its line. dtective prints one annotation per
problem, for example:

```text
::error file=zephyr/boards/nxp/mimxrt1170_evk/mimxrt1170_evk.dtsi,line=240,title=dtective conflict::GPIO_AD_31 is also m2_bt_module's pin (w-disable-gpios)%0Amove lpspi1 to a free pin or disable one of the two, at zephyr/boards/nxp/mimxrt1170_evk/mimxrt1170_evk.dtsi:240
```

A command that fails, for example on a build that cannot be found, exits with status 2. Every command and option is in
[docs/usage.md](docs/usage.md#command-line).

## Linux kernel trees

dtective opens a Linux kernel's devicetree too. Give it a `.dtb` in a kernel build, and it reads the build's
preprocessed source, `.config` and compiled objects: Sources and Files show the `.dtsi` and `.dts` lines that write
each node, Files its binding's description, and Kconfig and Context the driver that takes it, built in or as a module,
or why the build left it out.

```sh
dtective node uart4 --build arch/arm/boot/dts/st/stm32mp135f-dk.dtb
```

```text
/soc/serial@40010000 &uart4
status okay · st,stm32h7-uart · serial

Files
st,stm32-uart.yaml  include: rs485.yaml · serial.yaml
│
└─┬ arch/arm/boot/dts/st/stm32mp131.dtsi:443  + compatible · reg · interrupts-extended · clocks · resets · wakeup-source
  │ · dmas · dma-names · status
  │
  └── arch/arm/boot/dts/st/stm32mp135f-dk.dts:570  + pinctrl-names · pinctrl-0 · pinctrl-1 · pinctrl-2  - dmas ·
      dma-names
       ~ status "disabled" → "okay"

Kconfig
● SERIAL_STM32 y · STMicroelectronics STM32 serial port support
  drivers/tty/serial/Kconfig:1408 · .config:3340
…
Context
implemented by
  drivers/tty/serial
    = stm32-usart.c:1682  built
…
```

`dtective ssh:root@HOST` opens the live tree of a running system and marks each node with what the kernel made of it:
a bound driver, a device without one, a deferred probe or no device. `node`, `find`, `board`, `pins`, `problems` and
`diff` work on kernel trees too. There `problems` runs dtc and dt-validate and checks for references to disabled
nodes, pin conflicts, overlapping registers and writes in the board's `.dts` that have no effect. `explain` reads a
kernel log or a `make CHECK_DTBS=y` log against the tree, and `dtective lsp` serves a kernel build's `.dtb` in your
editor.
[docs/usage.md](docs/usage.md#linux-kernel-trees) covers a `.dtb` alone, the live tree and what stays Zephyr only.

## Documentation

- [docs/usage.md](docs/usage.md) describes the blocks, the layout, the keys, the Problems panel, build errors,
  editing, the command line and Linux kernel trees.
- [docs/editors.md](docs/editors.md) sets up the language server in VS Code, Zed and other editors.
- [docs/configuration.md](docs/configuration.md) lists every entry of `config.toml`, the colour palettes among them.
- [docs/install.md](docs/install.md) gives every way to install dtective, building from source among them.
- [docs/pinmaps.md](docs/pinmaps.md) explains how pins are decoded and how to add a vendor.
- [docs/maintaining.md](docs/maintaining.md) covers development, the workflows and releases.
- [CONTRIBUTING.md](CONTRIBUTING.md) says how to report a problem and send a change.

## Licence

Apache-2.0, see [LICENSE](LICENSE).
