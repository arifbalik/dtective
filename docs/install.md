# Install

dtective installs five ways: from crates.io, from PyPI, as a prebuilt binary, from source, or as a module of a Zephyr
workspace. The editor extensions for VS Code and Zed are described in [editors.md](editors.md).

The `dtc` rows of the Problems panel also need `dtc` on the `PATH`. A kernel build's own `scripts/dtc/dtc` comes
first when there is one.

| Way | Needs | Gives you |
|-----|-------|-----------|
| [crates.io](#from-cratesio) | A Rust toolchain | `dtective` built for your machine |
| [PyPI](#from-pypi) | Python 3.8 or newer | `dtective` in your Python environment, no Rust toolchain needed |
| [Prebuilt binary](#prebuilt-binary) | Linux (x86_64, aarch64, armv7), macOS, or Windows on x86_64 | One binary |
| [Source](#from-source) | A Rust toolchain and `git` | `target/release/dtective`, or `dtective` installed by cargo |
| [Zephyr workspace](#in-a-zephyr-workspace) | `west` | `west dtective`, `west build -t dtective` and devicetree errors explained during `west build` |

## From crates.io

With a Rust toolchain from [rustup.rs](https://rustup.rs), run:

```sh
cargo install dtective
```

## From PyPI

In the Python environment of your Zephyr workspace, run:

```sh
pip install dtective
```

The package carries the prebuilt binary for Linux and macOS on x86_64 and arm64 and for Windows on x86_64, so no Rust
toolchain is needed. On other systems pip builds dtective from source, which needs one.

## Prebuilt binary

Each release has a static binary for Linux on x86_64, aarch64 and 32-bit Arm (armv7), binaries for macOS on Apple
silicon and Intel, one for Windows on x86_64, a `SHA256SUMS` file and the VS Code extension as `.vsix` files with
dtective inside, one per system except armv7.

The install scripts pick the binary for your machine, check it against `SHA256SUMS` and put it on your `PATH`. On
Linux and macOS, and in Git Bash on Windows:

```sh
curl -fsSL https://github.com/arifbalik/dtective/releases/latest/download/install.sh | sh
```

`install.sh` puts dtective in `~/.local/bin`, or in `DTECTIVE_INSTALL_DIR` when that is set. It tells you when that
folder is not on your `PATH`, and when another dtective earlier on the `PATH` would run instead.

On Windows, in PowerShell:

```powershell
irm https://github.com/arifbalik/dtective/releases/latest/download/install.ps1 | iex
```

`install.ps1` puts `dtective.exe` in `%LOCALAPPDATA%\Programs\dtective`, or in `DTECTIVE_INSTALL_DIR`, and adds that
folder to your user `PATH`.

You can also download a binary from the [latest release](https://github.com/arifbalik/dtective/releases/latest) by
hand and check it with `sha256sum --check --ignore-missing SHA256SUMS`. It then needs `chmod +x` on Linux and
macOS, and macOS may block its first run until you allow it under Privacy and Security in the System Settings. On
Windows, rename it to `dtective.exe` and put it in a folder on the `PATH`.

## From source

dtective needs a stable Rust toolchain from [rustup.rs](https://rustup.rs), version 1.90 or newer. Clone the
repository:

```sh
git clone https://github.com/arifbalik/dtective
cd dtective
```

Then build the binary, which ends up in `target/release/dtective`:

```sh
cargo build --release
```

Or install it into cargo's `bin` directory instead:

```sh
cargo install --path .
```

The `dtc` rows of the Problems panel need `dtc` on the `PATH`, as for every other way.

## In a Zephyr workspace

1. Add dtective to the projects of your `west.yml`:

   ```yaml
       - name: dtective
         url: https://github.com/arifbalik/dtective
         revision: v0.1.0
         path: modules/tools/dtective
         west-commands: zephyr/west-commands.yml
   ```

2. Run `west update`:

   ```sh
   west update
   ```

If your manifest imports `submanifests`, as Zephyr's own does, the same entry can go under `manifest: projects:` in
a file of its own there, such as `zephyr/submanifests/dtective.yaml`.

### Running it

After `west update`, these two commands work as they are:

```sh
west dtective
west build -t dtective
```

Both run the `dtective` on the `PATH`. When there is none, dtective is found in this order:

1. The first run downloads the release binary for the version in the module's `Cargo.toml`, checks it against that
   release's `SHA256SUMS` and keeps it in `~/.cache/dtective/<version>/bin`, or under `$XDG_CACHE_HOME` when that is
   set.
2. If the host has no prebuilt binary or that version has no release yet, `cargo` builds dtective into the same
   folder.
3. Without `cargo`, the command prints how to install dtective.

A `west build` that fails on a devicetree error also prints dtective's explanation under the error, as
[usage.md](usage.md#errors-in-west-build) describes.
