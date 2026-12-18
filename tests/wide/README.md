# Wide test

The wide test builds Zephyr applications on many boards, runs dtective's command line over every build
and counts what it could not classify or decode. `expected-summary.txt` holds the counts of the last
reviewed run, and a change to the model shows up as a diff against it.

## What it builds

`run.sh build` runs Zephyr's twister with `--build-only` in three sets, each into its own folder
under `builds`:

- hello: `samples/hello_world` on every board in `boards.txt`.
- shell: `samples/subsys/shell/shell_module` on the same boards with the driver classes in
  `CLASSES` switched on, so that most nodes of each board get a driver.
- drivers: every scenario of `tests/drivers/build_all` and `samples/sysbuild/with_mcuboot` on
  its integration platforms, which bring hundreds of sensor, display and other device nodes.

The boards in `boards.txt` cover every SoC vendor HAL of the west workspace and the main
architectures. A failed build is recorded and kept. Most builds fail after the devicetree is
generated, and dtective still reads such a build, only without its objects.

## What it checks

`run.sh scan` runs `board`, `pins`, `problems` and `node --all` with `--json` on every image of
every build, records each exit status and time, and turns the reports into fact lines with
`facts.jq`. A build that stopped before its devicetree gets `explain` on its `build.log` instead.
`run.sh summary` counts the facts into `summary.txt` and compares it with `expected-summary.txt`.
The summary lists:

- the twister status of the builds in each set
- the command runs that failed or panicked, and the number of nodes read
- for each category, every compatible, binding folder or message with its count: nodes with a
  binding but no kind, compatibles without a binding, binding folders without a family, serial
  ports without a speed, memory without a region, okay nodes with a binding but no driver and no
  reason, okay nodes whose pinctrl pins are not decoded, file rows that change nothing, the
  explained logs of builds without a devicetree, and the problems by group, severity and message
  with node names and numbers left out

`slowest.txt` lists the 40 slowest command runs. Times vary between runs, so the summary leaves
them out.

## Running it

`run.sh` with no argument runs all three steps, and `run.sh build hello` rebuilds one set. It needs:

- `ZEPHYR_BASE` set to the Zephyr tree to build, inside a west workspace, and the Zephyr SDK.
  Check out a fixed commit there, for example in a git worktree, to pin the revision.
- `python3` and `west` from the workspace's Python environment on the `PATH`, with
  `west packages pip --install` run for the Espressif boards
- `jq` and a release build (`cargo build --release`)

These variables change the defaults:

| Variable | Default |
|----------|---------|
| `DTECTIVE_WIDE_OUT` | `wide-out` in the current directory: builds, results and the summary |
| `DTECTIVE_WIDE_JOBS` | 16: parallel compile jobs and parallel scans, all at nice 19 |
| `DTECTIVE_BIN` | `target/release/dtective` of this repository |
| `DTECTIVE_WIDE_BOARDS` | `boards.txt` here: the board targets of the hello and shell sets |
| `DTECTIVE_WIDE_EXPECTED` | `expected-summary.txt` here: the summary to compare with |

Only Zephyr is pinned, so `revisions.txt` in the output records the Zephyr commit and every module
revision from `west list`. The expected summary comes from Zephyr 41dcb539e91 and the module
revisions in `revisions.txt` here, on a machine without esptool, so its Espressif builds stopped
after their devicetree.

After a change that moves the counts on purpose, review `summary.txt` and copy it over
`expected-summary.txt`.

## Zephyr tracking

The weekly `zephyr-tracking` workflow runs the hello and shell sets on Zephyr main with the five boards of
`tracking-boards.txt` and compares the summary with `tracking-summary.txt`. The expected file comes from Zephyr
41dcb539e91 on a machine without esptool, like the full one. Zephyr's CI image has esptool, so the Espressif
builds there go further than the expected file says until it is updated from the summary of a workflow run.

## Linux

`linux.sh` runs `node --all`, `problems` and `pins` with `--json` on every dtb under `arch/*/boot/dts` of the kernel
build directories it is given, and writes `summary.txt` with one section per build directory:

- the kernel release and the version of the build's own dtc
- the command runs that exited 0 (or 1 for `problems`, which means it found problems) and those that failed, and
  the number of runs that panicked
- facts by category: how each dtb was read, with its origins or from the blob and why, the panics and non-zero exits
  by message, dtc's syntax errors, the other problems (dtc's and pin conflicts) by group, the dtbs that use no
  pin, and the dtbs whose tree differs from the blob in its number of nodes or properties
- the ten slowest dtbs and the time of all the runs

The command line does not show the parse errors of dtc's annotated text, so the last count stands in for them: a
parse error leaves nodes or properties out. The blob side is the dtb as the build's dtc prints it, and dtective's
side is the properties in effect in each node's file rows. dtc adds `phandle` and the contents of `__symbols__` and
the fixup nodes itself, so both sides leave them out. A tree read from the blob has no file rows, so only its nodes
are compared.

`linux.sh BUILD_DIR...` scans and writes the summary, `linux.sh scan BUILD_DIR...` only scans, and
`linux.sh summary` writes the summary of the last scan again. It needs `jq`, a release build and kernel build
directories made with `make dtbs`. `DTECTIVE_WIDE_OUT` (default `wide-linux` in the current directory),
`DTECTIVE_WIDE_JOBS` and `DTECTIVE_BIN` work as above.

`linux-summary.txt` is the summary of the last reviewed run, over Linux 7.3.9 built with `multi_v7_defconfig` and
`defconfig` for arm64, and Linux 5.10.276 with `multi_v7_defconfig`, all with `LLVM=1`. Times vary between runs.
