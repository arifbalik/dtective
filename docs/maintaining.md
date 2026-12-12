# Maintaining

This page is for maintainers. It covers the GitHub workflows and their settings, how a release happens, what to do
when the weekly Zephyr run opens an issue, and how to test dtective and remake the README's images.

## Workflows

dtective runs four GitHub workflows and Dependabot.

| Workflow | Runs on | Does |
|----------|---------|------|
| `ci.yml` | every push and pull request | The checks of AGENTS.md, then `cargo deny check` with `deny.toml`. |
| `release-plz.yml` | pushes to `main` | Opens or updates the release PR, and releases when that PR is merged. |
| `release.yml` | `v*` tags, and calls from `release-plz.yml` | Builds the binaries for Linux, macOS and Windows, publishes the release, then adds the VS Code extension. |
| `zephyr-tracking.yml` | Mondays, and by hand | Builds five boards on Zephyr main and checks dtective against them. |

Dependabot (`.github/dependabot.yml`) opens a pull request each week for cargo and for the actions. Minor and patch
updates come grouped in one pull request per ecosystem, and each major update comes on its own.

The cargo-deny check fails on a security advisory and on a licence missing from `allow` in `deny.toml`, and warns about
duplicate crate versions. When a new dependency brings a licence that is fine to use, add it to `allow`.

## Settings and secrets

Each workflow asks for the permissions it needs, so the default read-only token is enough. Some repository settings and
one secret are needed. Set them on GitHub:

1. In Settings, Actions, General, turn on "Allow GitHub Actions to create and approve pull requests". release-plz
   needs it to open the release PR.
2. On crates.io, create an API token with the `publish-new` and `publish-update` scopes. Once the crate exists, limit
   the token to `dtective`. Store it as the repository secret `CARGO_REGISTRY_TOKEN`.
3. Add two rulesets in Settings, Rules. The ruleset `main` covers the default branch: no deletion and no force
   push, signed commits, a linear history, changes through a pull request merged by squash or rebase, and the
   `check (linux)` and `deny` jobs of `ci` passing. The ruleset `release tags` keeps `v*` tags from being moved or
   deleted. Put the admin role on the bypass list of both.
4. In Settings, General, turn off merge commits, keep squash and rebase, and set both to take the pull request's
   title and description, so that what lands on `main` keeps the Conventional Commits title of the pull request.
   Turn on deleting head branches after a merge.

Commits that release-plz and Dependabot make through the GitHub API, and merges made on github.com, carry GitHub's
signature, so the signing rule lets them through. Pull requests opened with the default token start no workflow, so
the release PR has no `ci` result: merge it with the admin bypass. The bypass also keeps direct pushes to `main`
working for the maintainer.

## Releases

release-plz takes the version bump and the changelog from Conventional Commits.

```mermaid
flowchart LR
    push["push to main"] --> pr["release PR<br>chore: release vX.Y.Z"]
    pr -- "you edit and merge" --> tag["tag vX.Y.Z<br>crate on crates.io<br>draft release"]
    tag --> rel["release.yml<br>binaries, SHA256SUMS, install scripts<br>release published"]
    rel --> vsix["VS Code extension"]
```

1. Every push to `main` makes release-plz open or update a pull request named `chore: release vX.Y.Z`. It bumps the
   version in `Cargo.toml` and `Cargo.lock` and adds the release to `CHANGELOG.md`.
2. Edit the PR if the changelog needs it, then merge it.
3. The merge makes release-plz tag `vX.Y.Z`, publish the crate to crates.io and draft a GitHub release with the
   changelog.
4. The same workflow then calls `release.yml`. It checks that the tag matches the version in `Cargo.toml`, builds the
   binaries, attaches them with `SHA256SUMS` and the install scripts to the draft, publishes it and adds the VS Code
   extension.

### What reaches the changelog

| Commit type | In the changelog |
|-------------|------------------|
| `feat`, `fix`, `perf`, `docs` | A section each |
| `test`, `ci`, `chore`, `build`, `style`, `refactor` | Left out, unless marked as breaking |

### Why the release PR needs a nudge

The release PR is opened with `GITHUB_TOKEN`, and GitHub starts no workflow for events made with that token. The `ci`
checks therefore do not run on the release PR by themselves. Close the PR and reopen it to start them.

For the same reason the tag starts nothing, which is why `release-plz.yml` calls `release.yml` itself. If release-plz
is ever given a personal or GitHub App token, the tag will start `release.yml` on its own, and the `binaries` job in
`release-plz.yml` should go.

### Commit signatures

release-plz makes its commits through GitHub's GraphQL API whenever it runs with the `github` forge, its default, so
they show as Verified with the GitHub Actions bot as author. The tags it creates through the API carry no signature.

### The first release

The first release PR is for 0.1.0, because nothing is on crates.io yet, and its changelog lists the whole history. Trim
it before merging.

### A release without release-plz

1. Set the version in `Cargo.toml`.
2. Publish with `cargo publish`.
3. Push a signed `vX.Y.Z` tag. `release.yml` builds the binaries and creates the release with notes that GitHub
   generates.

## Zephyr tracking

```mermaid
flowchart LR
    cron["Monday, or by hand"] --> build["Zephyr main in its CI image<br>hello and shell sets on the tracking boards"]
    build --> pinmaps["cargo test pinmaps"]
    build --> summary["wide summary vs<br>tracking-summary.txt"]
    pinmaps -- fails --> issue["issue opened or updated"]
    summary -- differs --> issue
    build --> artifact["tracking artifact<br>summary, revisions, twister logs"]
```

Every Monday `zephyr-tracking.yml` checks out Zephyr main and runs Zephyr's own CI image, whose tag it reads from
Zephyr's twister workflow. West fetches only the HALs of the boards in `tests/wide/tracking-boards.txt` and those whose
headers `src/pin.rs` cites. The workflow builds the hello and shell sets of the wide test on those boards, scans the
builds and runs two checks: `cargo test pinmaps`, which fails when a pin controller header no longer holds the lines a
layout cites, and a comparison of the wide summary with `tests/wide/tracking-summary.txt`.

When either fails, the workflow opens an issue named "Zephyr main changed the pin maps or the wide summary", or updates
it while it is open. The issue names the Zephyr commit and shows the end of the test output and the summary diff. Every
run uploads the summary, the module revisions and the twister logs as the `tracking` artifact.

### Handling the issue

1. For a pinmaps failure, read the new header and fix the row and the lines it cites, as [pinmaps.md](pinmaps.md)
   describes.
2. For a summary diff, decide whether each change comes from Zephyr or shows a gap in dtective. Fix what dtective gets
   wrong, with the full wide test where the change is large.
3. Once the remaining diff is expected, copy `summary.txt` from the run's `tracking` artifact over
   `tests/wide/tracking-summary.txt` and commit it.
4. Close the issue. The next run opens a new one if something still differs.

The committed summary was made on a pinned Zephyr without esptool, so the first run will differ at least in the
Espressif builds. Update the file from that run.

The workflow caches the west modules and cargo's files. GitHub drops caches that nobody used for seven days, so a
weekly run often starts cold and takes a few minutes longer.

## Development

Run the tests with:

```sh
cargo test
```

Tests that need Zephyr's bindings or sources look for a west workspace in `DTECTIVE_WORKSPACE`, else in `~/Work`, and
skip without one. Tests against a real build skip when it is missing.

### The west build cases

`tests/wrap/run.sh` builds `tests/wrap/app` for the STM32U083C-DK once per devicetree mistake, with dtective as a
module, and prints each compiler or linker error with the explanation under it. Run it in a west workspace with the
Zephyr SDK, with the dtective to test first on the `PATH`:

```sh
cargo build --release
PATH=$PWD/target/release:$PATH tests/wrap/run.sh
```

Each case is a `CASE` in `tests/wrap/app/src/main.c`, or in `src/cases.cpp` and `src/inst.c` for the `cpp_` and
`inst_` cases, with its overlay or Kconfig file, when it has one, in `tests/wrap/app/cases`. `ok` builds clean,
`not_devicetree` must get no explanation, and `configure_bad_label` stops in CMake, where dtective does not run.

### The gallery

```sh
cargo test gallery::gallery -- --ignored
```

This draws every block, the layout at several widths, every popup, the command palette and the help into
`target/gallery.html`, so a change to a block can be judged in a browser without clicking through dtective.

### The images of the docs

The GIF and screenshots in `docs/media` come from the i.MX RT1170 EVK shell sample built with every driver class on, in
`dtscope-big/mimxrt1170_evk-all` under the workspace, and from the TSC test build in `dtscope-tsc`.
`docs/media/make.sh` remakes them:

1. `cargo test media -- --ignored` draws each screen into an HTML page in `target/media` with the gallery's colours.
2. `chromium` photographs the pages.
3. `ffmpeg` makes the GIF and the PNGs with a 128-colour palette.

The VS Code pictures, `editor*.png` and `lsp-*.png`, are taken by hand: `make.sh` says how. `west-build.png` comes
from the log fixture `tests/fixtures/logs/a-console-off.log`, so it needs no build.

### The logo

`docs/media/logo.py` draws every picture of the logo from the `LOGO` parameters at its top: the README's stills and
moving GIFs in `docs/media`, `social.png`, the VS Code icon `editors/vscode/icon.png`, the half-block text logo that
`install.sh` and `install.ps1` print, and the braces at the foot of the TUI's `?` help in `src/tui/palette.rs`. To
change the logo, edit a value in `LOGO` and run `python3 docs/media/logo.py`, which needs numpy and ffmpeg. The same
parameters always give the same files. GitHub takes the social preview only by hand, so upload `docs/media/social.png`
in Settings, General, Social preview.
