# Using dtective

This page is the reference for the terminal interface, the command line and the west command. [README.md](../README.md)
covers starting dtective, and [install.md](install.md) covers installing it.

- [Screen layout](#screen-layout)
- [Blocks](#blocks): [Nodes](#nodes), [Sources](#sources), [Files](#files), [Kconfig](#kconfig), [Context](#context)
- [Problems](#problems)
- [Build errors](#build-errors)
- [Editing and live reload](#editing-and-live-reload)
- [Copying names](#copying-names)
- [Keys](#keys)
- [Command line](#command-line)
- [Linux kernel trees](#linux-kernel-trees)
- [West](#west)

## Screen layout

Over 100 columns, Nodes takes the left side, Sources sits beside Kconfig over Context, and Files runs under both. The
`nodes_width` and `text_width` entries of the configuration set how wide Nodes and Sources are.

![The dtective screen over 100 columns, with a numbered badge on each block](media/screen.png)

At 100 columns or fewer, Nodes and Sources share the top, Files comes under them, and Kconfig and Context take turns in
the bottom block. Left and Right in that block switch between the two.

![The dtective screen at 96 columns: Nodes and Sources on top, Files, then Kconfig with a switch to Context](media/layout-narrow.png)

The `blocks` entry sets which blocks show. A long line goes on under the value it belongs to, so tables and
`name  value` rows keep their columns at any width.

The title bar names the open file on the left, and on the right the application's directory, the board in bold and the
last two parts of the build directory. A file opened on its own leaves the right side empty.

## Blocks

| Block | Shows |
|-------|-------|
| Nodes | The nodes as a tree, by kind or as a board, with filters for okay nodes, devices and problems. `/` filters it. |
| Sources | The node in each file that writes it, then merged, with problems marked on their lines. |
| Files | The node's binding, then every file that writes the node, in build order, with what each changes. |
| Kconfig | The symbols that build the node's driver or that the devicetree switches for it, and why the node gets no device. |
| Context | Everything that uses the node, from its driver to the nodes that reference it. |

### Nodes

The top line names the three views, Tree, Kind and Board, and `v` shows the next one. The bottom border shows the
filter keys, shorter as the block narrows, down to `v · o · d · !`, with the filters that are on in bright:

- `o` keeps the nodes with status okay.
- `d` keeps the nodes that become a Zephyr device. dtective finds them by the `__device_dts_ord_<N>` symbols in the
  build's object files, so this filter needs a build.
- `!` keeps the nodes that the checks mark with ✗ or ▲.

The title names the filters that are on and counts the nodes they keep, such as `Nodes · okay · devices · 19`. A parent
of a kept node stays, dim, and so does a node that a jump selects outside the filters. A click on a view's name or a
key on the border works too. The selected node stays selected when the new view shows it, else its nearest shown parent
is selected.

dtective saves the view and the filters as the default for the next start, in `layout.nodes`,
`layout.nodes_enabled_only`, `layout.nodes_devices_only` and `layout.nodes_problems_only`, keeping the config file's
other entries and comments.

#### Find

`/` opens a find line at the top of the block. Every view keeps the rows of the nodes the text finds, and the tree
selects the first one. Enter or Down ends the typing, and Esc closes the find and puts the tree back as it was.

The text finds a node whose name, label or compatible holds it, matching case. It also finds nodes by what they
use:

| Typed | Finds | Reason |
|-------|-------|--------|
| A pin name, such as `PA13`, `GPIO_AD_31` or `P0.04`, in any case, with or without leading zeros | The nodes that claim the pin | `pin PA13 gpios` |
| `0x` and hex digits, such as `0x4001` or `0x0800` | The nodes whose `reg` starts with the digits, counted as an 8-digit address when they begin with 0; if none does, the nodes whose `reg` holds the address | `reg 0x40010000`, or `reg 0x40010000 holds 0x40010004` |
| A bus controller's name or label, such as `i2c5` | The controller and the devices on its bus | `on i2c5 0x14` |
| `irq` and a number, such as `irq 53` or `irq 0x35`, in any case | The nodes that take the interrupt: on a GIC the number after the type, else the first cell. dtective knows a GIC by its binding or an `arm,gic` compatible | `SPI 53` or `PPI 13` on a GIC, else `irq 53` |

In Tree, a node found this way shows the reason after its name in place of its compatible until the find closes. Kind
and Board keep the found nodes' rows without a reason, plus every row whose text holds the find text in any case, such
as a baud rate or a `/chosen` role. When the text is a pin name, Board keeps that pin's rows in place of the pin rows of
the found nodes. Kind lists only nodes that have a kind, so a button under `gpio-keys` has no row there.

#### Tree

A row shows the node's label, or its name, in the colour of its kind's family, then its name, compatible and bus
dimmed. A problem mark keeps its colour.

| Family | Colour |
|--------|--------|
| Memory | yellow |
| Communication | cyan |
| Sensors and input | green |
| Timing | magenta |
| GPIO and pins | light cyan |
| A node without a family | blue |

The node keeps that colour wherever dtective names it: in the Sources text, in references and in links. Each colour is a
role in the `[colors]` part of the config file, see [Configuration](configuration.md), and `c` switches between the
built-in palettes.

The kind is the folder of the node's binding under `dts/bindings`, such as `serial`, `i2c` or `sensor`, with these
exceptions:

- A memory region (`zephyr,memory-region`, `mmio-sram` or `device_type = "memory"`) is `memory`.
- A child of `fixed-partitions` is `partition`, a `simple-bus` is `bus`, and `/cpus` and its CPUs are `cpu`.
- A node whose binding sits straight in the board's or the application's own `dts/bindings` is `board-local`. Its name
  is bold in the plain text colour, and a dim `board` or `app` before its compatible says where the binding lives.

One fact follows where the kind has one: the size of a memory region or partition, the `current-speed` of a serial port,
the `clock-frequency` and device count of a bus controller, or the `ngpios` of a GPIO expander. A node on a bus ends
with the controller and its address, such as `on i2c5 0x5d`.

#### Kind

![The Kind view: families with node counts, okay nodes with their pins and roles, disabled nodes folded](media/nodes-kind.png)

Kind sorts the nodes into families: Memory, Communication, Sensors and input, Timing, GPIO and pins, System (blue),
Display and video (light magenta), Board-local, and Other (grey). A family's row counts its nodes, the okay ones and the
ones with problems. Under it come its okay nodes, each with:

- the address, size and region name of a memory region, else the node's fact,
- the bus and address it sits on,
- the pins it holds while running,
- its roles from `/chosen`,
- its worst problem.

A dim line at the end folds the disabled nodes. A family of 12 rows or fewer starts open. The driver of a node is in
Context.

#### Board

![The Board view with the memory map, the buses, a pin grid with four conflicts and the chosen roles](media/board.png)

Board has four sections:

- The memory map lists the memory regions by address, each with a bar on a log scale. A region that overlaps another
  carries that problem.
- Buses lists each bus controller with its devices by address.
- Pins draws a line of 16 cells for each GPIO port with a claimed pin. A longer port takes more lines, each named by its
  first pin, such as P0.16. A cell is a dot in the family colour of the node that holds the pin, dim when no node holds
  it while running, a red ✗ for a conflict and a muted dot for a free pin. The title counts the pins in use and the
  conflicts, and the pins that two enabled nodes use at run time follow the grid as rows of their own.
- Roles lists the nodes that `/chosen` names, with their roles, such as `console`.

Enter or Right opens a grid line into its pin rows, and a click on a cell opens the line at that pin. In Kind and Board,
moving onto a row selects its node, Enter or a click folds or unfolds a row, and `+` and `-` open or close them all.

#### Pin rows

![A pin conflict picked in the Board view, with Context listing both users of the pin and the lines that claim it](media/pin-row.png)

A pin row names the pin as the vendor does, such as PD6 on STM32, P2.6 on Nordic or GPIO_AD_24 on i.MX RT, then the
nodes that use it by label, with the pin's function, such as `uart4 TX`, or the GPIO property.

A node claims a pin with a GPIO property such as `gpios` or `cs-gpios`, or through a pinctrl state whose `pinmux`,
`pins` or `psels` cells dtective decodes. [Pin maps](pinmaps.md) lists the vendors it decodes. A GPIO line of a
controller dtective cannot place keeps the controller's label and the line number.

A user is dim when its node is disabled or takes the pin only in a state other than `default`, such as `sleep`. A pin
that only dim users take reads `free`. A pin that two enabled nodes use at run time is red and marked ✗.

Moving onto a pin row selects the pin's first user. Context lists every user with its function, property, state and the
line that sets it. Enter moves to Context, where Enter on a user goes to its node.

### Sources

![The Sources block of the TSC node: the SoC dtsi, the board dts, the test overlay, then the merged node with its macros](media/sources.png)

Sources shows the selected node as each file writes it, in build order, then as the build merged it, and cannot be
typed into.

- Each file's block keeps that file's line numbers, under a rule that names the file and line.
- The merged node from `zephyr.dts` comes last, under a double rule. The `generated` colour can tint it.
- A child node takes one line, `name { … };`, and Enter on it goes to the child.
- A file opened on its own has one block and no merged part.
- The property under the cursor is bold in every block that holds it.

Enter on a rule opens your editor at that file and line, and Enter elsewhere follows the first link on the line.

#### API macro rows

With a build, dim rows over the node give the names C code and CMake reach it by: first the C names, such as
`node = DT_NODELABEL(usart2)`, its other labels, aliases, instances, path, ordinal and chosen names and
`DEVICE_DT_GET(node)` when the build makes a device of it, then the CMake calls that find it, such as
`dt_nodelabel(node NODELABEL usart2)` with the path they return.

Under the property under the cursor, rows tagged `C` and `CMake` show how code reads it, with `node` for the first name
and each value as this build has it. The C values come from `devicetree_generated.h`, and the CMake values from
`edt.pickle.cmake`, else from the merged tree the way Zephyr's `gen_dts_cmake.py` derives them.

| Property | C | CMake |
|----------|---|-------|
| Most properties | `DT_PROP(node, current_speed) = 115200` | `dt_prop(v PATH ${node} PROPERTY current-speed)` |
| `reg` | `DT_REG_ADDR`, `DT_REG_SIZE`, `DT_NUM_REGS` | `dt_reg_addr`, `dt_reg_size`, `dt_num_regs` |
| `interrupts` | `DT_IRQN`, `DT_IRQ(node, priority)` | `dt_prop` |
| A phandle array, such as `clocks` or `dmas` | The controller, such as `DT_CLOCKS_CTLR(node) = DT_NODELABEL(rcc)`, `DT_PHA_BY_IDX` for each cell, and the count, such as `DT_NUM_CLOCKS` | none |
| A nexus map, such as `gpio-map` | `DT_MAP_LEN` and the `DT_MAP_ENTRY_*_BY_IDX` macros | none |
| `ranges` | `DT_NUM_RANGES` and the `DT_RANGES_*_BY_IDX` macros | `dt_prop` |
| `pinctrl-0` and the other states | `PINCTRL_DT_DEV_CONFIG_GET(node)` | `dt_prop` |
| `status` | `DT_NODE_HAS_STATUS_OKAY(node) = 1` | `dt_node_has_status(v PATH ${node} STATUS okay)` |
| `compatible` | `DT_NODE_HAS_COMPAT` for each compatible | `dt_prop` |

On `/chosen` and `/aliases` the rows give each entry by name, such as `DT_CHOSEN(zephyr_console) =
DT_NODELABEL(usart2)`, and `DT_HAS_CHOSEN` or `DT_HAS_ALIAS`. The cursor steps over macro rows, a click on a label in
them goes to its node, and `y` copies them, see [Copying names](#copying-names).

#### Long arrays and maps

![The gpio-map of a connector as a table: the count, the macro shape, then one row per entry with its parent as a link](media/sources-table.png)

When a phandle array, a map or a `reg` with many blocks passes eight rows, it becomes a table: the count, the shape of
the macros with `i` for the index, and one row per entry with its controller or parent as a link and a column per cell.
A map's row also names the macro the source wrote, such as `A0` for `ARDUINO_HEADER_R3_A0`. Eight rows show, then the
number of the rest.

#### Problem marks

![A pin conflict marked with a red cross in the Sources gutter, and its message in the status line](media/problem-mark.png)

A line that a problem points at shows ✗ for an error or ▲ for a warning in the gutter, in the file the problem names and
in the merged node. With the cursor on it, the status line gives the problem, see [Problems](#problems).

### Files

![The Files block of the TSC node: its binding, then the SoC, board and overlay with what each adds and changes](media/files.png)

Files shows where the node comes from. The first line names the binding file and, after `include:`, every file it
includes, nested includes too. `required:` and `optional:` list the properties the binding file declares itself, each
cut to one line with the number left over. With the text cursor on a property, the next line gives its name, the
include that declares it when the binding does not, the values its `enum` allows and the first sentence of its
description. A node without a binding gets one line that says why.

Below come the files that write the node, in build order, each one step in from the one before: usually the SoC's
`.dtsi`, the board's `.dts`, then the application's overlays. A row gives the file and line, then what it changes:

| Mark | Meaning |
|------|---------|
| `+` | The properties the block adds. |
| `-` | The properties that a `/delete-property/` removes. |
| `~` | The old and the new value of each property the block changes, on a line of its own when the row has no room. |

A write that leaves the value as it was is left out. The property under the text cursor shows its value as written, and
the change the build ends up with says `← in effect`. A problem shows on the row of the file it points at.

dtective reads these blocks from `zephyr.dts.pre`, the preprocessed devicetree next to `zephyr.dts`, so the list also
holds values a later file overwrites. A file opened on its own, or a build without `zephyr.dts.pre`, has the file itself
as the only row.

With the block focused, Up and Down pick a file: the binding, an include or a file row. Enter or `e` opens your editor
at its line. A click on a file name or a `file:line` does the same, and a click elsewhere on a row picks its first file.

### Kconfig

The Kconfig block needs a build and shows one line per symbol. dtective reads the Kconfig files once, in the background,
when it starts.

![The Kconfig block of lpuart1: its driver symbol built, a symbol the devicetree switches, and the enabled symbol](media/kconfig-built.png)

A green dot marks the driver symbol, with its value and prompt, and the next line gives the file and line that define
it and its line in `.config`. A symbol counts as the driver only when the `CMakeLists.txt` next to its Kconfig file, or
one directory up, names it, so a driver's options, such as a timeout, do not count.

A yellow triangle marks a symbol the devicetree switches for this node: a Kconfig line that passes the node's
compatible, label, path, alias or chosen name to a `$(dt_*)` function, or a `select` that a built driver makes only when
another compatible is enabled. The line says whether it is on and why, such as
`no okay st,stm32-uart node has st,sw-rts-gpios`, and symbols with the same reason share a line with a count. A yellow
circle says the node is disabled and names the okay nodes that use its driver.

The last line is the `DT_HAS_<compatible>_ENABLED` symbol, with its value and `.config` line, or why the compatible gets
none. dtective shows only the symbols this build can reach and the conditions it decides, so a compatible that many
SoCs use, such as `fixed-clock`, does not bring in their symbols.

![The Kconfig block explaining why the DAC driver is not built and the line to add to prj.conf](media/kconfig.png)

When the driver is not built, a red cross names it and the rows under it trace why: each condition that holds, dimmed
with its value, then the one that fails, with where it is defined and whether a `select` or `imply` reaches it, such as
`nothing selects it`. When that symbol is off because of another, such as a menu inside a menu, the chain goes one level
deeper per symbol. For an okay node a fix line lists every symbol to set, outer menus first, such as
`CONFIG_NETWORKING=y CONFIG_ETH_DRIVER=y CONFIG_MDIO=y in prj.conf`. For a disabled node the fix starts with
`status = "okay"` on the node.

![The full Kconfig entries of lpuart1's symbols in a popup: conditions, defaults and selects](media/kconfig-entries.png)

`?` shows each symbol's full entry: the `if`, `menu` and `choice` around it and its `depends on`, `default` and
`select` lines. Enter or a click on a symbol opens its Kconfig line in your editor, and a click on a place such as
`Kconfig.tsc_keys:4` or `.config:919` opens that file there.

### Context

![The Context block of lpuart1 with its driver, the objects that use it, its tests and the nodes it needs](media/context.png)

Context groups the uses of the node, in this order, each file under the first group that applies:

1. Not ready at boot, when the boot check finds the node: the chain down to the first broken dependency, and the fix.
2. The driver of the node's compatible, and whether the build compiles it.
3. The compiled objects that reference its device.
4. The sources and headers that name its compatible, labels, aliases or chosen entries.
5. The Kconfig lines that pass the node to a `dt_*` function.
6. The build tooling sections below.
7. Zephyr's dependency graph in both directions, leaving out the ancestors and descendants the tree shows.
8. The nodes that reference it.

`=` marks an exact use, `~` a text match and `&` a reference from another node. When nothing uses the node, a sentence
says so. Without a build only the references between nodes are known.

![The Context block of a flash chip: CMake calls with one not run, the linker script region and the flash runner address](media/context-tooling.png)

| Section | Shows |
|---------|-------|
| used in CMake | The calls of Zephyr's devicetree CMake functions, such as `dt_chosen` and `dt_reg_addr`, that name the node by label, alias, chosen name, path or compatible. |
| used in the linker script | The lines of `zephyr/linker.cmd` that name the node's `zephyr,memory-region`, and the `MEMORY` region Zephyr makes from a chosen node. |
| used by the flash runner | On the node that `west flash` takes its address from, when a runner in `zephyr/runners.yaml` passes `--dt-flash=y`, worked out the way Zephyr's runners do. |
| used in tests and samples | The scenarios in the application's `sample.yaml`, `testcase.yaml` or `tests.yaml` whose `filter:` names the node in a `dt_*` function, or one line naming the nodes the filters do name. |
| used by other images | In a sysbuild build, the images with a node at the same path, whether it is okay there and its chosen names there. |

The CMake section reads only the files that `build.ninja` says the build read, and checks each call against the `if()`
blocks around it and `.config`: `=` ran, a dim `○` did not and says why, such as
`not run: if(NOT CONFIG_XIP), XIP=y · .config:85`, and `~` marks a condition dtective cannot decide, such as a CMake
variable or a call inside a function. When a later call takes the path a call returned, the line names the variables
they set, as in `dt_chosen(… "zephyr,sram") · RAM_ADDR, RAM_SIZE`.

In the linker script, `RAM` comes from `zephyr,sram`, `FLASH` from `zephyr,flash` or `zephyr,code-partition`, and `ITCM`
and `DTCM` from the chosen nodes of those names. A region links only when its `ORIGIN` is the node's address and its
`LENGTH` fits the node's size, and the values show decoded, as in `ORIGIN = 0x20000000, LENGTH = 32 KiB`.

Enter on a tooling line, or a click on a file name in Context, opens your editor at its line, such as
`input_tsc_keys.c:24`, or at the top for a name without one. The directory over a group opens nothing.

## Problems

![The Problems panel with a pin conflict and the line that causes it](media/problems.png)

`p` opens the Problems panel beside Nodes, with what dtective found in the merged tree in eight groups:

| Group | Found by |
|-------|----------|
| binding | Checks against the Zephyr bindings, as edtlib makes them: required properties, types, enums, constants, and properties the binding does not declare, with the closest declared name. |
| reference | Unknown labels, wrong cell counts, and references or chosen entries that name disabled nodes. |
| dtc | `dtc` run on the merged tree with the flags Zephyr uses, its lines mapped back to the sources. |
| schema | On a kernel build, dtschema's `dt-validate` run on the `.dtb` against the build's processed schema, as `make CHECK_DTBS=y` runs it. |
| conflict | A pin, a register range, an interrupt or a DMA channel that two enabled nodes claim. |
| override | Writes in the application's overlays that a later overlay replaces, blocks that write into a disabled node, and overlays in the application that the build did not read. |
| boot | Devices that cannot be ready at boot because their driver uses a device that is not ready. On a kernel tree with a log, the lines of the kernel log that name a node. |
| build | Devicetree errors in the build log, when there is one. |

On a kernel build dtective runs dtc, dt-validate and four checks of its own: references to disabled nodes that a
driver needs, pin conflicts, overlapping registers, and writes in the board's `.dts` into nodes that stay disabled. A
`.dtb` alone and a live tree have no sources and no schema, so they skip dt-validate and the last check. With a log,
its lines that name a node join the boot group, and the messages dt-validate printed in it join the schema group. See
[Zephyr only](#zephyr-only).

Each row shows the node, a message and the line to fix, from the origin comments in `zephyr.dts`. The selected row also
shows why it is a problem, what to change and the line with a caret under the place. Enter selects the node and closes
the panel, and `e` opens your editor at the line. The checks run at start and each time the tree is read again. `dtc`,
`dt-validate` and the build log run in the background, and the panel shows while they run.

### Marks

Nodes marks a node with ✗ for an error or ▲ for a warning, and the status line counts both. Three findings are marked ○
and not counted: a write with no effect, a device's reference to a disabled node that the build shows its driver does
not use as a device (such as a UART that only reads a disabled clock's frequency), and a chosen entry or alias naming a
disabled node that no compiled code takes as a device. Sources marks the same lines, see
[Problem marks](#problem-marks).

### Fixes

When dtective knows the fix exactly, the status line says so and `f` writes it into an override block in the
application's overlay, see [Writing fixes](#writing-fixes), then reads the tree again. There are two such fixes:

- A property the binding does not declare, one or two letters off a declared one or differing only in `_` and `-`, is
  renamed and keeps its value.
- A disabled node that an okay node or a chosen entry references gets `status = "okay";`.

### Override checks

The override and boot groups need a build. dtective takes the applied overlays from `build_info.yml` and every write, in
build order, from `zephyr.dts.pre`. It checks only the application's overlays, so the board `.dts` overriding the SoC
`.dtsi` is never reported.

An overlay is reported as not read when the build skipped it and its name is one Zephyr looks for on this board, a
`FILE_SUFFIX` variant of one, or starts with the board name but names none of its targets. Zephyr looks for overlays
only on the first CMake run, so an overlay added later is reported too, with a pristine build as the fix. Each message
names the overlay this board reads. A build given its own `DTC_OVERLAY_FILE` skips the search, so nothing is reported
as not read there.

### Boot check

The boot check walks Zephyr's dependency graph, counting a dependency only when the object that defines the device
references the dependency's device, so a clock read only for its frequency does not count. The first broken link is a
node that is not okay, has no built driver, or has `zephyr,deferred-init`. A build that links cannot reference a missing
device, so in practice the check finds `zephyr,deferred-init` chains and builds that failed to link. A build that
stopped before it compiled every source may lack a driver's object, so there a missing driver does not count.

### Conflict checks

A pin conflict is an error, and the other conflicts are warnings. The checks skip sharing that boards and drivers do on
purpose:

- A node's default and sleep states may share a pin, and so may a node's pinctrl pin and its own GPIO on it, as with I2C
  bus recovery pins.
- One LED offered through both `gpio-leds` and `pwm-leds` shares its pin.
- Register ranges count only for nodes with a compatible whose addresses reach the CPU through `ranges`, and not on
  native boards such as `native_sim`.
- A memory region inside another node's range, such as the PSRAM an XSPI controller maps, is a window onto it.
- Two nodes on one interrupt line with the same driver, such as STM32 ADC1 and ADC2, share it through that driver.
- A DMA channel counts when the controller's binding names a `channel` cell.
- A node never conflicts with a node above it.
- A register range, interrupt or DMA channel that only `.dtsi` files give both nodes is the SoC's design, as when
  Nordic's CLOCK and POWER share an address.
- A kernel tree gives many ranges twice by design, so there a range inside another, the registers of a `syscon` or
  `simple-mfd` node, and on a tree without sources two nodes of one compatible do not count.

## Build errors

![A build error explained: the log line, the decoded ordinal and its node, the checks with one failing, and the fix](media/build-error.png)

A failed build often ends in an error that names no node, such as `'__device_dts_ord_59' undeclared`. dtective decodes
device ordinals, `DT_` macros and the devicetree errors CMake prints, checks the node against the build (its status,
driver, and the chosen entry or alias that names it) and ends with the line to change.

The log comes from `--log <file>`, or from `build.log` in the build directory, for example after
`west build 2>&1 | tee build/build.log`. Its errors form the build group of the Problems panel, and Enter on one opens
the popup above: the log line, the decoding, the code that uses the node, each check with ● or ✗, and the fix with the
line quoted. Enter goes to the node, `e` opens your editor at the fix, and Up and Down step through the errors. A
devicetree file opened on its own with `--log` has its errors checked against that file.

The same decoding works without the terminal interface:

```sh
west build 2>&1 | dtective explain
dtective explain --build build build/build.log
```

`dtective explain` reads the log from a file, or from standard input, checks it against the build in the current
directory or `--build`, and prints each error's log line and what the popup shows, or JSON with `--json`.

On a kernel tree, a `.dtb` or a live tree, `explain` and `--log` read a kernel log instead. It comes from a pipe, as in
`dmesg | dtective explain --build <dtb>`, from a file, or on a live tree from the system's own `dmesg`, which dtective
runs over the same ssh. dtective ties each line to its node by the device name, such as `40010000.serial`, or by the
node's path, and says what the line means for the node: a probe still deferred at the end of boot and what it waits
for, a failed probe with its error named, a supply the kernel replaced with a dummy regulator, an `OF:` message, a pin
the kernel refused, a failed clock, reset or phy lookup, or a device link that fw_devlink could not make. When the
tree already shows a refused pin as a conflict, the conflict's row says so. The lines form the boot group of the
Problems panel. Lines of these kinds that name no node of the tree are only counted.

A log of `make CHECK_DTBS=y` goes the same way. dtective reads the messages dt-validate printed for this `.dtb`, leaves
out those of other blobs, and shows each on its node with the line to change. In Problems they form the schema group,
unless dt-validate runs on the build itself and gives them again.

## Editing and live reload

Sources is view-only: you edit in your editor, and `f` writes a problem's fix.

### Opening your editor

`e` opens your editor at what is under the cursor: in a file's block that line, in the merged node the file and line its
origin comment names, in Files the picked file. The `editor` entry of the configuration names the command, else dtective
runs `$VISUAL` or `$EDITOR` with `+<line> <file>`. A terminal editor has the terminal until you close it, and a
graphical one returns at once. dtective reads the file again each time it changes on disk.

### Writing fixes

`f` writes the fix into an override block for the node in the build's last overlay, or creates the board overlay Zephyr
looks for, such as `boards/nrf54h20dk_nrf54h20_cpuapp.overlay` for `nrf54h20dk/nrf54h20/cpuapp`. `zephyr.dts` shows the
change only after the next build, and a new overlay file only after the build is configured again, such as with
`west build -p`. dtective never builds, and the status line says when sources are newer than the build. On a line with
several problems, `f` fixes the worst one that has a fix. While the overlay has a syntax error or already holds the fix,
`f` writes nothing.

In an editor, `dtective lsp` offers the same fix as a quick fix on the problem's line, see
[Quick fixes](editors.md#quick-fixes).

### Live reload

About once a second dtective looks at the modification times of `zephyr.dts`, `zephyr.dts.pre`, `.config`,
`devicetree_generated.h`, `compile_commands.json` and the build log, and reads the build again when one changed. The
selection, scroll and view stay. For three seconds an accent dot `•` follows each node whose properties changed, in
every view, and the status line says how many changed.

## Copying names

`y` copies the macros Sources shows for the cursor's line, one per press, in the order they are drawn, and the status
line names the one copied and the next. On a property's line these are its C macros, then its CMake calls. On any
other line they are the node's names, starting with its first C name and its devicetree name, `&x` or the path. On the
`tsc` node of a TSC build that gives `DT_NODELABEL(tsc)`, `&tsc`, `DT_INST(0, st_stm32_tsc)`,
`DT_PATH(soc, tsc_40024000)`, `DEVICE_DT_GET(node)`, `dt_nodelabel(node NODELABEL tsc)` and
`dt_comp_path(node COMPATIBLE st,stm32-tsc INDEX 0)`. Without a build, `y` copies only the first two.

On a property shown as a table, `y` copies the entry on the cursor's line, such as
`DT_MAP_ENTRY_PARENT_BY_IDX(DT_NODELABEL(arduino_header), gpio_map, 12)`. A click on a macro copies it.

The terminal sets the clipboard from an OSC 52 sequence, which works over ssh too. tmux needs `set-clipboard on`.

## Keys

The footer shows `↑↓←→ move`, `Enter open`, `Esc close`, `/ find`, `? help` and `Ctrl-P commands`, plus `v next view`
and `o okay only` while Nodes has the focus, and the panel's keys while Problems is open. `?` lists every action with
its key:

![The help popup listing every action by group with its key and what it does](media/help.png)

| Key | Action |
|-----|--------|
| Up, Down, PageUp, PageDown, Home, End | Move or scroll in the focused block. |
| Left, Right | Fold and unfold nodes; scroll long lines in the text; switch between Kconfig and Context where they share a block. |
| Enter | Open: from Nodes, move to the text; in the text, open a rule's file, go to a child or follow the first link; in Files, open the picked file; in Kconfig and Context, follow the picked link or open its line; in the Problems panel, go to the node, or explain a build error or a line of the kernel log. |
| Esc | Close a popup, the palette, the Problems panel, the find or the filter; else go back to Nodes, and from Nodes quit. |
| Backspace, Alt-Left | Go back to the view you left with the last jump. |
| Alt-Right, Shift-Backspace | Go forward to the view the last Backspace left. Shift-Backspace works only in terminals that report it. |
| Tab, Shift-Tab | Move between blocks. |
| / | Find nodes by name, label, compatible, pin, address, bus or interrupt, see [Find](#find), or find in the node's text when Sources has the focus. |
| ? | Show every action with its key; in Kconfig, each symbol's full entry. |
| Ctrl-P, : | Open the command palette. |
| e | Open your editor at what is under the cursor, or at the selected problem. |
| y | Copy the macros of the cursor's line, one per press, see [Copying names](#copying-names). |
| f | Write the fix for the problem on the cursor's line into the application's overlay. |
| p | Open or close the Problems panel. |
| c | Switch to the next colour palette, terminal, quiet or contrast, and save it as the default. |
| +, - | In Nodes: expand every node, or collapse all but the root and the parents of the selected node. |
| v | In Nodes: show the next view, Tree, Kind or Board. |
| o | In Nodes: show only the okay nodes, or every node again. |
| d | In Nodes: show only the nodes that become a device, or every node again. |
| ! | In Nodes: show only the nodes with a problem, or every node again. |
| q, Ctrl-Q, Ctrl-C | Quit. |

The `[keys]` table of the config file gives actions other keys, see [Configuration](configuration.md#keys). The footer,
the help and the palette then show those keys.

The mouse selects nodes, places the cursor and scrolls. A click on a link follows it, a click on a macro copies it, and
a click on a file name opens your editor at the line after it, or at the top. File names work this way everywhere, the
build's own files too, such as `zephyr.dts` in the title bar and `.config` in Kconfig.

### Command palette

![The command palette with "collapse" typed: Collapse all first, then a matching node](media/palette.png)

Ctrl-P or `:` lists every action with a short description and its key. Typing filters it: the letters must appear in
order, gaps allowed, so `cae` finds Collapse all. Matches are highlighted, the best first, and nodes whose label, name
or path match join the list. Up and Down pick, Enter runs and Esc closes.

| Group | Actions |
|-------|---------|
| Navigate | Back, Forward, Next block, Previous block, Find, Go to node, Commands, Help, Quit |
| View | Kconfig: full entries, Problems, Expand all, Collapse all, Next colour palette |
| Edit | Open in editor, Copy, Fix, Reload, Save screen as HTML, Save screen as SVG |

Picking a row that only changes the view, which is Problems, Expand all, Collapse all or a node, shows it behind the
list at once. Enter keeps it, and Esc, Ctrl-P or any other way of closing puts the view back; a node shown this way is
not a jump for Backspace. Reload, Open in editor, Fix, Quit and the other actions run only on Enter.

Save screen as HTML and Save screen as SVG write the screen in its colours into the current directory, named after the
selected node, such as `dtective-uart4.svg`. An existing file is kept and the new one gets `-1`, `-2` and so on. The
status line names the file, or says why it could not be written.

### Links and jumps

Node paths such as `/soc/serial@40010000`, references such as `&uart4` and labels are links, underlined in every block,
the Problems panel and popups. A click selects the node and moves the text to it. In Kconfig and Context, Up and Down
pick a line with a link and Enter follows it; the tooling lines of Context open their file instead.

Following a link is a jump, and so is picking a node in the palette or Go to node, going to a problem's node and Enter
on a pin row. Each jump records the selected node, the focused block, the cursor and scroll of each block, the picked
file and link, and the Nodes view with its filters. Backspace or Alt-Left goes back and Alt-Right forward, until the
next jump drops the views ahead. Picking another node in the tree counts too: a click is one step, and a run of arrow
keys one step back to where it started. dtective keeps the last 100 views and skips one whose node is gone after a
reload. In the find and the palette, Backspace deletes as usual.

## Command line

The commands print what the blocks show, for the build in the current directory or the build, application directory,
devicetree file, `.dtb` or live tree given with `--build`, as text or, with `--json`, as JSON for scripts and editor
plugins.

On a terminal the text has the TUI's colours from `[colors]`, and each `file:line` is an OSC 8 hyperlink that
terminals open on a click. `NO_COLOR` drops the colours but keeps the links, and a pipe or file gets neither.
`--color always` keeps the colours in a pipe, for `less -R`, and `--color never` drops them on a terminal. JSON and
`--format github` never carry colours or links.

`--format html` prints the text as a web page and `--format svg` as a picture, to redirect into a file. Both use the
config's colours on a dark background, whatever `--color` says, and have no links.

```sh
dtective node uart4 --build build
dtective node /soc/serial@40010000 --prop current-speed --json
dtective problems --build build
dtective pins
dtective board --json
dtective find PA13
dtective pins --format svg > pins.svg
dtective diff build-hello build-shell
```

The README shows the output of [each command](../README.md#command-line-and-ci).

### Commands

```text
usage: dtective [--log LOG] [--at FILE:LINE] [BUILD-DIR | APP-DIR | DEVICETREE-FILE | DTB]
       dtective [--log LOG] [--build DTB] ssh:HOST|/sys/firmware/fdt
       dtective node LABEL|PATH|--all [--prop NAME] [--log LOG] [--build DIR | [--build DTB] ssh:HOST] [--json | --format html|svg]
       dtective problems [--log LOG] [--build DIR | [--build DTB] ssh:HOST] [--json | --format github|html|svg]
       dtective pins [--build DIR | [--build DTB] ssh:HOST] [--json | --format html|svg]
       dtective board [--build DIR | [--build DTB] ssh:HOST] [--json | --format html|svg]
       dtective find TEXT [--build DIR | [--build DTB] ssh:HOST] [--json | --format html|svg]
       dtective diff BUILD-A BUILD-B [--json | --format html|svg]
       dtective explain [--build DIR | [--build DTB] ssh:HOST] [--json | --format html|svg] [LOG | -]
       dtective lsp
       dtective help
```

| Command | Prints |
|---------|--------|
| (none) | Opens the terminal interface on a build, an application with a `build/` directory, a file, a `.dtb` or a live tree, see [Linux kernel trees](#linux-kernel-trees). |
| `node LABEL\|PATH` | One node: its path, labels, status, compatible and kind, then the Files and Kconfig blocks, the full Kconfig entries of `?`, the Context and Problems blocks, then its C and CMake names as over its block in Sources. |
| `problems` | Every problem of the Problems panel, by group, each with why, the fix and the line to fix. |
| `pins` | First the pins two enabled nodes use at run time, each user on its own line with its function, property and line, then every claimed pin in port order with its users, a conflict marked ✗. A pin a board shares on purpose, as with one LED offered as a GPIO LED and a PWM LED, says why. Without colour, a disabled user is marked (disabled). |
| `board` | The memory map, the buses with their devices by address, and the roles that `/chosen` gives nodes. |
| `find TEXT` | Each node that `/` finds in Tree, see [Find](#find), in tree order: its label or name, its path and the reason. The words after `find` are joined with spaces, so `find irq 53` needs no quotes. When it finds nothing, it prints nothing, or `[]` with `--json`, and exits with status 1. |
| `diff A B` | What changed from build A to build B: nodes only one has, status changes, property values that differ, and the problems B adds or no longer has. |
| `explain` | The devicetree errors in a build log, see [Build errors](#build-errors). On a kernel tree, a `.dtb` or a live tree, the lines of a kernel log that name its nodes, and the messages dt-validate printed for its `.dtb` in a build log. |
| `lsp` | Nothing: it runs the language server over standard input and output, see [editors.md](editors.md). |
| `help` | Every command and option. |

### Options

| Option | Meaning |
|--------|---------|
| `--build DIR` | The build, application directory, devicetree file, `.dtb` or `ssh:HOST` to read. The default is the current directory. Beside a live tree, it takes the `.dtb` of the kernel build the system runs. |
| `--log FILE` | A build log for `node`, `problems` and the Problems panel, or on a kernel tree a kernel log or a `make CHECK_DTBS=y` log. The default is the build's `build.log`. On a live tree the terminal interface reads the system's kernel log instead. |
| `--at FILE:LINE` | Opens the terminal interface on the node this line of an overlay, `.dts` or `.dtsi` writes, with the Sources cursor on the line. When the line writes no node, dtective opens as usual and says so. |
| `--prop NAME` | With `node`: also the property's binding, the file whose value takes effect, and its C macros and CMake calls with their values, such as `DT_PROP(node, current_speed) = 115200`. |
| `--all` | With `node`, in place of the name: every node in file order, after one scan of the build, as one JSON array with `--json`. |
| `--json` | Print the report as JSON. For `node` it also holds every macro `devicetree_generated.h` defines for the node and property. The first field, `tree`, says what was read: `zephyr`, `linux` for a kernel build, `dtb` for a blob or a live tree, or `dts` for a file. A kernel tree read from its blob adds `no_origins` with the reason. |
| `--format NAME` | `html` prints the coloured text as a web page and `svg` as a picture, each a whole file. With `problems`, `github` prints one GitHub Actions annotation per problem. Not with `--json`. |
| `--color WHEN` | `auto`, the default, colours on a terminal, `always` in a pipe too, and `never` not at all. |
| `-h`, `--help` | Every command and option. |
| `-V`, `--version` | The name and version, such as `dtective 0.1.0`. |

### Exit status

| Status | Meaning |
|--------|---------|
| 0 | The command ran. |
| 1 | `problems` found an error, `diff` found that the builds differ, or `find` found no node. |
| 2 | A mistake on the command line, after which dtective prints the error and the usage, or a build that cannot be found, after which it prints only the error. |

In an application that is not built yet, dtective says so and names the `west build` command to run. A build that
stopped before Zephyr wrote `zephyr/zephyr.dts` gets its own message, because the fix is in the build's first error.

`node`, `problems` and `diff` scan the build's sources and Kconfig files first, which takes a few seconds on a large
build.

### In CI

`dtective problems` exits with status 1 on an error, so a CI job can run it after `west build`. With
`--format github` a pull request shows each problem next to its line:

```yaml
      - run: dtective problems --build build --format github
```

An annotation's path is relative to the checkout (`GITHUB_WORKSPACE`, or the current directory outside GitHub Actions)
when the file lies in it, else to the west workspace.

## Linux kernel trees

dtective also opens the devicetree of a Linux kernel: a `.dtb` in a kernel build, a `.dtb` on its own, or the live tree
of a running system. It reads what `make dtbs` left and never builds.

### A kernel build

Give dtective the path to a `.dtb` the build wrote, in the explorer or with `--build`:

```sh
dtective arch/arm/boot/dts/st/stm32mp135f-dk.dtb
```

dtective walks up from the `.dtb` to the directory with the kernel's `.config`, and from there to the source tree,
for an `O=` build too. The title bar names the board, the kernel version and the build directory. From the build it
reads:

- `.<board>.dtb.dts.tmp`, the preprocessed source next to the `.dtb`, which the build's `scripts/dtc/dtc`, else `dtc`
  on the `PATH`, prints with the file and line of each node and property, so Sources and Files show every `.dtsi` and
  `.dts` that writes a node,
- `.<board>.dtb.cmd`, for the include paths and the warning flags Kbuild gave dtc,
- `.config`, for the value of each Kconfig symbol,
- the `.o.cmd` files and `*.mod` lists, for the drivers the build compiled and the modules they went into.

Without dtc, or for a `.dtb` that `fdtoverlay` made, the tree comes from the blob and a line over Sources says why.
On a kernel build directory itself, `dtective <dir>` lists the directory's `.dtb` files and exits with status 2.

The oldest kernel build dtective reads is 5.10. Its dtc prints phandles as numbers, which dtective turns into
references from the `phandle` properties. Open a `.dtb` of an older build on its own, as a blob.

### A .dtb on its own

A `.dtb` outside a kernel build opens as a blob, without the file and line of anything and without Kconfig. Labels
come from its `__symbols__` node, else nodes go by path, and a phandle becomes a reference where its property's name
says it is one, such as `clocks` or `interrupt-parent`.

### Bindings

Files names the schema under `Documentation/devicetree/bindings` that lists the node's compatible, with the property
under the cursor and the first sentence of its description. dtective looks for the tree's compatibles at each start
and keeps no cache. dtschema's `dt-validate` checks the tree against the bindings when it is on the `PATH` and the
build has `Documentation/devicetree/bindings/processed-schema.json`, and each of its messages shows as a warning in the
schema group of Problems. When either is missing, the checked line at the top of Problems names what is missing and
the command that provides it. A `make CHECK_DTBS=y` log given with `--log` brings the same messages, see
[Build errors](#build-errors).

### Used by

The Kconfig block shows the symbol that builds the node's driver, its value in `.config`, `y`, `m` or not set, and
the Makefile line that compiles it. When the driver is not built, the rows under it trace why as they do on a Zephyr
build, though with no fix line: each condition in the kernel's Kconfig files with its value in `.config`, then each
Makefile line on the way to the driver that enters a directory only when a symbol is on, while that symbol is off,
such as `obj-$(CONFIG_QCOM_TSENS) += qcom/`. Context names the driver under `implemented by`: the source file whose
match table holds the node's compatible and whether the build compiled it, into the kernel or as a module:

```text
Context
implemented by
  drivers/mfd
    = stm32-timers.c:351  module stm32-timers.ko
```

The first compatible with a driver wins, and the others are listed under `fallbacks`. An AMBA device has no
compatible a driver matches: the kernel reads its peripheral ID from the device at boot, and Context says so unless
the node gives `arm,primecell-periphid`. `named in code` lists the other sources that name a compatible. The compiled
files are read at start, and the whole source tree is searched the first time a node shows.

### Pins

`dtective pins`, Board and Find show the GPIO lines of every controller, and the pinctrl pins of STM32, Rockchip,
Samsung, BCM2835, Atmel and pinctrl-single, and of every controller whose configurations name pins or groups by string.
Any other pin controller gets one line, such as `iomuxc not decoded yet: GPIO only`. A pin two enabled nodes request is
an error, as the kernel refuses the second request. On a live tree, as in `dtective pins ssh:HOST`, they also read from
debugfs what holds each pin in the kernel, and mark a pin where the kernel and the tree disagree.
[Pin maps](pinmaps.md#kernel-trees) gives the details.

### The live tree

`ssh:HOST` in place of a build reads the tree of a running system with the system's `ssh`, and `/sys/firmware/fdt`
reads the system dtective runs on, such as a board with the 32-bit Arm binary from [install.md](install.md). Only root
may read `/sys/firmware/fdt`, so the host is usually `root@HOST`. One walk reads the blob, the device the kernel made
for each node and its driver, the deferred probe list and the pin map from debugfs, `/proc/config.gz`, and the
kernel's module files in `/lib/modules`, which name the module that would drive each node.

```sh
dtective ssh:root@mp135
```

A mark after each node's name says what the kernel made of it:

| Mark | State |
|------|-------|
| ● | A driver is bound to the node's device. With `--build`, it also marks a node that kernel code set up at boot without a driver, such as the timer through a `*_OF_DECLARE` table, or a syscon no driver matches. |
| ○ | The node has a device and no driver holds it. Without `--build`, dtective cannot see code that sets a node up at boot, so Context only says that no driver is bound. |
| ◐ | The device waits in deferred probe, with the kernel's reason in Context. |
| · | The kernel made no device a driver could bind for the node. A cpu or a class device, such as an MDIO bus or a regulator, does not count. |
| ? | No driver holds the device, and without debugfs dtective cannot tell whether it waits. |

The title bar gives the host and the time of the read. `r` reads the tree again, and the status line gives the new
time and each node whose state changed, with its old and new state. In Nodes, `d` keeps the nodes with a device.

`--build` with the path to a `.dtb` of the kernel the system runs adds that build's labels, bindings, drivers and
Kconfig lines, while the values still come from `/proc/config.gz`. `diff` compares a built `.dtb` with the live tree,
and matches each phandle of the live tree by the node it points at:

```sh
dtective ssh:root@mp135 --build arch/arm/boot/dts/st/stm32mp135f-dk.dtb
dtective diff arch/arm/boot/dts/st/stm32mp135f-dk.dtb ssh:root@mp135
```

### Building a kernel for dtective

How much dtective shows depends on how the kernel and the image on the system were built:

| Build with | With it | Without it |
|------|------|------|
| dtschema's `dt-validate` on the `PATH`, and `Documentation/devicetree/bindings/processed-schema.json` in the build, which `make dt_binding_schemas` writes on Linux 6.11 and later and `dt-mk-schema` on older kernels | Problems shows dt-validate's messages on the build's `.dtb` in the schema group. | The checked line names what is missing and the command that provides it. |
| `CONFIG_IKCONFIG` and `CONFIG_IKCONFIG_PROC`, for `/proc/config.gz` | With `--build`, Kconfig gives each symbol's value in the running kernel. | Kconfig gives the values in the build's `.config`. |
| The dtb built with symbols: `DTC_FLAGS=-@ make dtbs`, or `KERNEL_DTC_FLAGS = "-@"` in Yocto | Nodes go by the labels in the blob's `__symbols__`. | Nodes go by path, unless `--build` gives the labels. |
| `CONFIG_DEBUG_FS`, with debugfs mounted on `/sys/kernel/debug` | Deferred probes show with the kernel's reason, and pins with what holds them, from `devices_deferred`, `pinctrl/*/pinmux-pins` and `gpio`. | A device without a driver is `?`, and pins show as the tree claims them. |
| The modules installed with `make modules_install`, whose depmod writes `modules.alias` beside `modules.builtin.modinfo` in `/lib/modules/<release>` | Without `--build`, Context names the module that would drive a node and says whether it is loaded or built in. If `modules.builtin.modinfo` lists the `of:` aliases of built-in code, Context also says when no module matches a device that has no driver. | The explorer's status line says that drivers are named only when bound. |
| A root login over ssh, as only root may read `/sys/firmware/fdt` | dtective reads the tree. | dtective stops and asks for `ssh:root@HOST`. |

### Zephyr only

On a kernel tree dtective writes no fixes: `f` says that fixes are Zephyr only, and the language server offers no
quick fix. Sources has no macro rows, and the conflict checks leave out interrupts and DMA channels, which the kernel
lets devices share. The checks against Zephyr's bindings need a Zephyr build too, as the checked line of `problems` says. On a kernel
tree, the override check runs when sources are present and the boot group fills from a kernel log. The `west dtective`
command and the build target belong to a west workspace.

## West

As a Zephyr module, dtective adds a `dtective` build target and a `west dtective` command. [install.md](install.md)
shows how to add the module and how both find the binary.

### Build target

`west build -t dtective` opens dtective on the build as `west build -t menuconfig` opens menuconfig, with or without
sysbuild, on the application image. To add the module to one build only, pass the dtective repository's path:

```sh
west build -b <board> <app> -- -DZEPHYR_EXTRA_MODULES=/path/to/dtective
west build -t dtective
```

West takes extension commands only from projects in the manifest, so a module added this way gets the build target but
not the command.

### Errors in west build

With the module in a build, dtective runs in front of each compile and link, and in front of ccache when the build
uses it. It passes the command's output on as it is and keeps its exit status, so the build passes or fails as it
would without dtective. When a command fails on an error that names a devicetree macro, such as `__device_dts_ord_59`
or `DT_N_ALIAS_led0_P_gpios`, dtective prints its explanation under the error, checked against that build: the node,
the file that sets its status, the driver and the Kconfig option it waits for, and the line to change.

It explains these mistakes, in C and C++, with gcc's wording and with clang's and LLVM's:

| Mistake | What dtective names |
|---------|---------------------|
| A node that is disabled, in the SoC, the board or an overlay, reached by label, path, alias, chosen entry or instance | The file and line that disable it, and the overlay line that enables it |
| A node whose driver is not built (a linker error) | The driver and the Kconfig line to add, or the line of a config file that turns it off |
| A compatible that no driver handles | The line that sets the compatible |
| A label, alias, chosen entry, path or child that does not exist | Similar names in the build, or the overlay line that deleted it |
| A label in the wrong case, or one that is also a C macro, such as `USART2` in ST's HAL | The label to use, and where the C macro is defined |
| A devicetree name written as in DTS: `serial@40004400` or `current-speed` in C | The C form, `serial_40004400` or `current_speed` |
| A property the node does not have, an entry past the end of a property, a pinctrl state the node lacks, a node without `reg` or interrupts | What the node has |
| `DT_INST` without `DT_DRV_COMPAT`, an instance past the last okay node, `DEVICE_DT_GET_ONE` of a compatible no okay node has | The okay nodes of the compatible, or the compatible the build has |
| A devicetree macro used without its header, such as `<zephyr/devicetree.h>` or `<zephyr/device.h>` | The `#include` to add |

An error that edtlib prints while CMake configures stops the build before anything is compiled, so
`west dtective --build` explains that one.

The module runs the `dtective` on the `PATH`, else the one `west dtective` keeps for the module's version. It leaves
the build alone when there is neither, or when that binary is older than this feature, and it downloads nothing. The
configure output says when it is on:

```text
-- dtective explains devicetree errors in this build: /home/me/.local/bin/dtective
```

`DTECTIVE_WRAP=n`, in the environment or passed as `-DDTECTIVE_WRAP=n`, turns it off. On a 160-file build it added
about 1% to the build time.

### Command

```sh
west dtective [-d <build>] [<file>]
west dtective [-d <build>] explain [<log>]
west dtective --build <west build arguments>
```

`west dtective` opens the build directory `west build` would use: `-d`, else `build.dir-fmt`, else `build`, and with
sysbuild the application image. A file argument opens that file instead, and `west dtective explain` runs
`dtective explain` against the build.

`west dtective --build` runs `west build` with the arguments that follow, shows its output and saves it as `build.log`
in the build directory. It then opens dtective with that log, so build errors show in the Problems panel even when the
build failed. When the build stopped before the devicetree was generated, it prints `dtective explain` for the log
instead.
