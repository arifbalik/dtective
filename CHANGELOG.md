# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/arifbalik/dtective/compare/v0.2.2...v0.3.0) - 2026-12-19

### Added

- *(linux)* open `.dtb` files from kernel builds (5.10+), standalone blobs, and live boards (`ssh:HOST`,
  `/sys/firmware/fdt`) with `--dtb` alias for `--build`
- *(linux)* read kernel YAML bindings, `dt-validate` schema checks, drivers, Kconfig symbols and why-not-built traces,
  and kernel log decoding (`explain` / `--log`)
- *(linux)* decode kernel pin maps and conflicts for STM32, Rockchip, Samsung, BCM2835, Atmel, `pinctrl-single` and
  string-based controllers, plus live pin owners from debugfs
- *(linux)* run disabled-supplier, board-override and register-overlap checks on kernel trees
- *(lsp)* serve devicetree sources of a kernel build's `.dtb`
- *(release)* add a static armv7 Linux binary
- *(tui)* show link hover and keyboard navigation for clickable words; nest reserved memory under its parent region

### Fixed

- *(live)* load file history from `--dtb` beside a live tree and classify `mmc-pwrseq-*` nodes as System
- *(tui)* colour deleted properties red in Files and trim long paths in Problems and explained popups

## [0.2.2](https://github.com/arifbalik/dtective/compare/v0.2.1...v0.2.2) - 2026-12-13

### Fixed

- *(release)* publish to every package manager again: 0.2.1 reached only crates.io and the GitHub release, so its
  key remapping comes to Homebrew, Scoop, winget, PyPI, the container and the editor extensions with this release

## [0.2.1](https://github.com/arifbalik/dtective/compare/v0.2.0...v0.2.1) - 2026-12-13

### Added

- *(tui)* rebind actions with a [keys] table in config.toml

### Documentation

- open the README with an overview of each interface
- describe dtective as browse and debug devicetrees
- *(readme)* add a badge for each place dtective is published

## [0.2.0](https://github.com/arifbalik/dtective/compare/v0.1.0...v0.2.0) - 2026-12-13

### Added

- *(west)* explain devicetree errors during west build
- *(explain)* explain the C mistakes behind devicetree errors
- *(cli)* print the version with -V or --version
- *(vscode)* ship dtective inside the extension, one package per platform, on Open VSX and the VS Code Marketplace
- *(install)* install with Homebrew (`brew install arifbalik/tap/dtective`), Scoop, winget, pip (`pip install dtective`)
  or the `.deb` and `.rpm` packages on the release

### Fixed

- *(cli)* say how to build an application that is not built yet
- print paths with / in messages on every system
- *(build)* read GCC's backslash escapes in Windows depfiles
- *(explain)* point the Kconfig fix at the fragment that wins

### Documentation

- add CONTRIBUTING.md
- *(logo)* add a tagline and turn the dot into devicetree parts in the banner ([#11](https://github.com/arifbalik/dtective/pull/11))

## [0.1.0](https://github.com/arifbalik/dtective/releases/tag/v0.1.0) - 2026-12-12

### Added

- *(install)* add one-line install scripts for Linux, macOS and Windows
- *(editors)* add the VS Code and Zed extensions
- *(zephyr)* add the module with the west command and build target
- explore Zephyr devicetrees in the terminal, on the command line and in editors

### Documentation

- describe dtective, its install, use, editors and maintenance
