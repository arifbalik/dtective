# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
