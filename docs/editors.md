# Editors

`dtective lsp` is a language server that shows in your editor what the last build made of your devicetree files. It
runs next to dts-lsp, which handles syntax, completion and navigation.

- [What it shows](#what-it-shows)
- [Which build it reads](#which-build-it-reads)
- [VS Code](#vs-code)
- [Zed](#zed)
- [Other editors](#other-editors)

## What it shows

### Problems

The problems of the Problems panel, each with its reason and fix, appear on every devicetree file the build read,
the SoC `.dtsi` files in the Zephyr tree too. On a kernel build's `.dtb` they are dtc's messages, the kernel checks and
dt-validate's messages, see [Problems](usage.md#problems), and none has a quick fix.

![VS Code with a pin conflict underlined in a board file and the Problems panel with one error and one warning](media/editor-problems.png)

### Quick fixes

A problem whose fix dtective knows exactly comes with a quick fix, such as "Enable lfclk in
nrf54h20dk_nrf54h20_cpuapp.overlay". It writes what `f` writes in the terminal, into the same overlay, see
[Writing fixes](usage.md#writing-fixes). It changes only the lines the fix needs, so unsaved changes elsewhere in the
overlay stay. Problems with the same fix get one quick fix between them, and a fix already in the overlay is not offered
again. A missing overlay is created if the editor can create files, and the quick fix's title then says to configure the
build again. An overlay outside the application gets no quick fix, and neither does an overlay with a syntax error, such
as a block not yet closed.

### Hovers and inlay hints in devicetree files

A hover on a node shows its status, its driver, the files that write it and what uses it.

![A hover on &tsc in an overlay: status, driver, the three files that write the node and its users](media/lsp-node.png)

A hover on a property shows its value in each file, in build order. Inlay hints at the end of a line give a node's
status and driver, or the value the line replaced. They show only in files inside the workspace folders.

![A hover on st,pulse-generator-prescaler showing <2> in the board file and <128> in the overlay, and inlay hints such as "was <2>, stm32u083c_dk.dts:173"](media/lsp-property.png)

### Hovers in C and C++

A hover on a node macro shows the node hover, with links to the lines that write the node. That covers
`DT_NODELABEL`, `DT_ALIAS`, `DT_CHOSEN`, `DT_PATH`, `DT_CHILD`, `DT_INST`, `DT_DRV_INST`, a name that a `#define`
sets to one of them, and any call that takes such a node, such as `DEVICE_DT_GET(TSC_NODE)`.

![A hover on DEVICE_DT_GET(TSC_NODE) showing the node's status, driver, files and users](media/editor.png)

A call that also names a property, such as `DT_PROP(node, prop)` or `GPIO_DT_SPEC_GET(node, prop)`, shows the
property hover. `DT_REG_*` shows `reg` and `DT_IRQ*` shows `interrupts`.

![A hover on DT_PROP(TSC_NODE, st_pulse_generator_prescaler) showing the value in each file](media/lsp-c-property.png)

Inside a function-like `#define`, a call on one of its parameters, such as `DT_PROP(node, group)`, shows a row for
each node the macro runs for, with the value and a link to its line, or "not set". A hover on the parameter itself
lists the nodes. dtective finds them by following the macro's callers in the same file, through other macros that
pass the parameter on, up to a `DT_FOREACH_CHILD`, `DT_INST_FOREACH_CHILD`, `DT_FOREACH_STATUS_OKAY` or
`DT_INST_FOREACH_STATUS_OKAY` call, or to a call that names a node.

![A hover on DT_PROP(node, group) inside a macro, with one row per TSC group node and its value](media/lsp-c-macro.png)

Anywhere else in C, dtective gives no hover and the C extension's hover shows alone.

### When the build is older than a file

The server never builds. It checks the build's outputs once a second and reads the build again when a rebuild
finishes. A file changed after the build keeps its problems with one more line: "The build is older than this file.
Rebuild to refresh what dtective shows."

The server also reads the `[zephyr]` table of [config.toml](configuration.md).

## Which build it reads

- The server takes the `build/` and `build-*/` directories at the top of each workspace folder, and the default
  image of a sysbuild build.
- A devicetree file gets the newest build that read it. A file outside the workspace folders, such as a board file in
  the Zephyr tree, gets the build of the last file you opened, if that build read it.
- A C file gets a loaded build that compiled it. Until one is loaded, it gets the build you picked, else the build of
  the last devicetree file you opened, else the newest build.
- The `builds` setting names the build directories instead, relative to the first workspace folder. An entry can
  also be a `.dtb` in a kernel build, which serves the files that went into it, as its preprocessed source names them.
  A devicetree file that went into none of these gets nothing, and the first such file you open brings a message that
  names the `.dtb` files served.

## VS Code

Install dtective from [Open VSX](https://open-vsx.org/extension/arifbalik/dtective) or the VS Code Marketplace,
or download the `.vsix` for your system from the
[latest release](https://github.com/arifbalik/dtective/releases/latest) and install it with "Extensions: Install from
VSIX..." in the command palette:

```sh
code --install-extension dtective-0.1.0-linux-x64.vsix
```

Each release has a package of the extension for `linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64` and
`win32-x64`, each carrying the matching dtective, so nothing else needs installing. `dtective-<version>.vsix`, without
a platform, carries no dtective and runs the one on the `PATH`. It needs VS Code 1.91 or newer.

It starts when you open a `.dts`, `.dtsi`, `.dtso` or `.overlay` file, or when a workspace folder has a build in
`build/` or another directory whose name starts with `build`.
Once started, it also serves C and C++ files. VS Code's search skips the files that `.gitignore` lists, so an ignored
build directory starts the extension only when it is `build/` itself. For syntax colours, also install a devicetree
extension such as DeviceTree (`plorefice.devicetree`).

| Setting | Default | Meaning |
|---------|---------|---------|
| `dtective.path` | `""` | The dtective program, as a path or a name on the `PATH`. Empty: the one that comes with the extension, else `dtective` on the `PATH`. Changing it restarts the server. |
| `dtective.builds` | `null` | Zephyr build directories or `.dtb` files in kernel builds to read, relative to the first workspace folder. Unset: `build/` and `build-*/` in each folder. |
| `dtective.inlayHints` | `true` | Show inlay hints in workspace files. |

```json
{
  "dtective.path": "/home/me/.local/bin/dtective",
  "dtective.builds": ["build-shell", "build-hello"],
  "dtective.inlayHints": false
}
```

The status bar names the current file's build and board, such as `dtective: build · stm32u083c_dk`. It turns to a
warning background with "built before this file changed" when the file is newer than the build. A click on it, or
"dtective: Pick the build" in the command palette, switches to another build that read the file.

"Open in dtective" runs `dtective --at FILE:LINE --build DIR` in a terminal, so the terminal interface opens on the
node and line under the cursor. You find it in the editor's title bar, in the command palette and at the end of a node
hover.

## Zed

The extension is not in the Zed registry yet, so you install it as a dev extension, which Zed builds with Rust from
rustup:

1. Install the devicetree extension (zed_devicetree) from Zed's extension list. It gives the devicetree language.
2. Clone dtective, run "zed: install dev extension" from the command palette and pick `editors/zed`.

The server also runs in C and C++ files, next to clangd. If your settings give C or C++ a `language_servers` list,
keep `"..."` in it or add `"dtective"`, or Zed leaves dtective out of those files.

The extension runs the `dtective` on the `PATH`. To run another one, set `binary.path` in the `lsp.dtective` entry of
Zed's `settings.json`, with `"arguments": ["lsp"]` next to it, as the path replaces the whole command. `builds` and
`inlayHints` work as in VS Code. Zed has no build in its status bar, so `builds` is how you switch builds.

```json
{
  "lsp": {
    "dtective": {
      "binary": {
        "path": "/home/me/.local/bin/dtective",
        "arguments": ["lsp"]
      },
      "settings": {
        "builds": ["build-shell"],
        "inlayHints": false
      }
    }
  }
}
```

## Other editors

Any editor with a language server client can run `dtective lsp` over standard input and output. The client must send
its workspace folders at start. Settings go in the initialization options or in `workspace/didChangeConfiguration`,
as `{"dtective": {"builds": ["build"], "inlayHints": true}}`.

For a status bar, the server sends a `dtective/build` notification for each open file, with the file's URI, the build
that serves it, whether the file is newer than that build and every build that read the file. The command
`dtective.useBuild` takes a build directory and switches the files that build read to it.
