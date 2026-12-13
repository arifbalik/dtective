<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/arifbalik/dtective/main/docs/media/logo-dark.gif">
  <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/arifbalik/dtective/main/docs/media/logo-light.gif">
  <img width="100%" src="https://raw.githubusercontent.com/arifbalik/dtective/main/docs/media/logo-light.gif" alt="The dtective logo, two pairs of braces round an orange dot with legs; the dot turns in turn into a CPU, a memory module, a thermometer, an LED, a clock and a bolt">
</picture>

</div>

# dtective for VS Code

This extension shows what the last Zephyr build made of your devicetree in the editor. It runs `dtective lsp`,
the language server of [dtective](https://github.com/arifbalik/dtective), and never builds anything itself.

![VS Code with a pin conflict underlined in a board file and the Problems panel with one error and one warning](https://raw.githubusercontent.com/arifbalik/dtective/main/docs/media/editor-problems.png)

- Problems from the build's devicetree, each with its reason and fix, on every file the build read, including the
  SoC `.dtsi` files in the Zephyr tree. Where dtective knows the exact fix, a quick fix writes it into your overlay.
- Hovers on nodes and properties: status, driver, the files that write the node, its users, and a property's value
  in each file in build order. Inlay hints give a node's status and driver, or the value a line replaced.
- Hovers in C and C++ on `DT_NODELABEL`, `DT_PROP`, `DEVICE_DT_GET` and the other devicetree macros, also inside
  your own `#define`s.
- The status bar names the current file's build and board and warns when the file is newer than the build.
  "Open in dtective" opens the terminal explorer on the node under the cursor.

![A hover on DEVICE_DT_GET(TSC_NODE) showing the node's status, driver, files and users](https://raw.githubusercontent.com/arifbalik/dtective/main/docs/media/editor.png)

## Install dtective first

The extension needs the `dtective` program on your `PATH`, or at the path in `dtective.path`:

| System | Command |
|--------|---------|
| Linux, macOS | `curl -fsSL https://github.com/arifbalik/dtective/releases/latest/download/install.sh \| sh` |
| macOS, Linux with Homebrew | `brew install arifbalik/tap/dtective` |
| Windows | `irm https://github.com/arifbalik/dtective/releases/latest/download/install.ps1 \| iex` |
| Windows with Scoop | `scoop bucket add arifbalik https://github.com/arifbalik/scoop-bucket`, then `scoop install dtective` |
| Any, with Rust | `cargo install dtective` |

For syntax colours, also install a devicetree extension such as DeviceTree (`plorefice.devicetree`).

## Settings

| Setting | Default | Meaning |
|---------|---------|---------|
| `dtective.path` | `"dtective"` | The dtective program, as a path or a name on the `PATH`. Changing it restarts the server. |
| `dtective.builds` | `null` | Build directories to read, relative to the first workspace folder. Unset: `build/` and `build-*/` in each folder. |
| `dtective.inlayHints` | `true` | Show inlay hints in workspace files. |

The extension starts when you open a `.dts`, `.dtsi`, `.dtso` or `.overlay` file, or when a workspace folder has a
build in `build/` or `build*/`. [docs/editors.md](https://github.com/arifbalik/dtective/blob/main/docs/editors.md)
covers which build each file gets and everything the server shows.
