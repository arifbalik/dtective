# Maintaining

This page is for maintainers. It covers the GitHub workflows and their settings, how a release happens, what to do
when the weekly Zephyr run opens an issue, and how to test dtective and remake the README's images.

## Workflows

dtective runs four GitHub workflows and Dependabot.

| Workflow | Runs on | Does |
|----------|---------|------|
| `ci.yml` | every push and pull request | The checks of AGENTS.md, then `cargo deny check` with `deny.toml`. |
| `release-plz.yml` | pushes to `main` | Releases when the version in `Cargo.toml` is not on crates.io yet, then uploads the Python wheels to PyPI. |
| `release.yml` | `v*` tags, and calls from `release-plz.yml` | Runs GoReleaser (`.goreleaser.yaml`): the binaries for Linux, macOS and Windows, `.deb` and `.rpm` packages, the release and the package managers. Then adds the VS Code extension. |
| `zephyr-tracking.yml` | Mondays, and by hand | Builds five boards on Zephyr main and checks dtective against them. |

Dependabot (`.github/dependabot.yml`) opens a pull request each week for cargo and for the actions. Minor and patch
updates come grouped in one pull request per ecosystem, and each major update comes on its own.

The cargo-deny check fails on a security advisory and on a licence missing from `allow` in `deny.toml`, and warns about
duplicate crate versions. When a new dependency brings a licence that is fine to use, add it to `allow`.

## Settings and secrets

Each workflow asks for the permissions it needs, so the default read-only token is enough. Some repository settings and
one secret are needed. Set them on GitHub:

1. On crates.io, create an API token with the `publish-new` and `publish-update` scopes. Once the crate exists, limit
   the token to `dtective`. Store it as the repository secret `CARGO_REGISTRY_TOKEN`.
2. Add two rulesets in Settings, Rules. The ruleset `main` covers the default branch: no deletion and no force
   push, signed commits, a linear history, changes through a pull request with merge commits as the only allowed
   method, and the `check (linux)` and `deny` jobs of `ci` passing. The ruleset `release tags` keeps `v*` tags from being moved or
   deleted. Put the admin role on the bypass list of both.
3. In Settings, General, allow merge commits only, with squash and rebase merging turned off. The linear history
   rule refuses merge commits, so no merge button on github.com can change `main`. Turn on deleting head branches
   after a merge.
4. For the package managers, add the secrets of the channels you want. `release.yml` skips a channel whose secret
   is missing. The AUR also waits for the repository variable `AUR_PUBLISH` to be `true`, so the key can be stored
   before the AUR account accepts it.

   | Secret | Channel | What it is |
   |--------|---------|------------|
   | `OVSX_PAT` | Open VSX | An access token from open-vsx.org, whose account owns the `arifbalik` namespace |
   | `VSCE_PAT` | VS Code Marketplace | An Azure DevOps token with Marketplace Manage. Without it, the run asks you to upload the vsix by hand |
   | `AUR_SSH_KEY` | AUR | The private SSH key of the AUR account that maintains `dtective` and `dtective-bin`, plus the variable `AUR_PUBLISH` |
   | `TAP_TOKEN` | Homebrew, Scoop | A fine-grained token with Contents read and write on `homebrew-tap` and `scoop-bucket` |
   | `WINGET_TOKEN` | winget | A classic token with `public_repo`. GoReleaser pushes to your fork of `winget-pkgs` and opens the pull request |

   PyPI needs no secret: on pypi.org, add a trusted publisher for the project `dtective` with owner `arifbalik`,
   repository `dtective` and workflow `release-plz.yml`, whose `pypi` job uploads the wheels.

   To see what a release would make without publishing anything, run `goreleaser release --snapshot --clean` with
   cargo-zigbuild and cargo-xwin installed. Everything lands in `dist/`.

Squash and rebase merges on github.com write new commits in place of the pull request's own, and a rebase merge
leaves them unsigned. To put the pull request's signed commits on `main` unchanged, merge it as a fast-forward
once its checks pass:

```sh
git fetch origin
git push origin origin/BRANCH:main
```

GitHub then marks the pull request merged. This needs the admin bypass, as does any other direct push to `main`.
The commits Dependabot makes through the GitHub API carry GitHub's signature, so its pull requests merge the same
way.

## Releases

A release starts only when a commit on `main` changes the version in `Cargo.toml`. Other pushes release nothing, so
docs and README changes can land at any time.

```mermaid
flowchart LR
    bump["version bump<br>merged to main"] --> tag["tag vX.Y.Z<br>crate on crates.io<br>draft release"]
    tag --> rel["release.yml, GoReleaser<br>binaries, .deb, .rpm, SHA256SUMS<br>release published"]
    rel --> pm["Homebrew, Scoop,<br>winget, AUR"]
    rel --> vsix["VS Code extension<br>Open VSX, Marketplace"]
```

1. On a branch, run `release-plz update`. It bumps the version in `Cargo.toml` and `Cargo.lock` from the Conventional
   Commits since the last tag and adds the release to `CHANGELOG.md`. Set the version by hand instead if you want
   another one, and write its `CHANGELOG.md` section, which becomes the release notes.
2. Commit it as `chore: release vX.Y.Z` and merge the pull request.
3. The push to `main` makes release-plz see a version that crates.io lacks. It tags `vX.Y.Z`, publishes the crate and
   drafts a GitHub release with that changelog section.
4. The same workflow then calls `release.yml`. It checks that the tag matches the version in `Cargo.toml` and runs
   GoReleaser, which builds the binaries and packages, attaches them with `SHA256SUMS` and the install scripts to the
   draft, publishes it and updates the package managers. The VS Code extension then goes onto the release and to
   Open VSX and the Marketplace.

### What reaches the changelog

| Commit type | In the changelog |
|-------------|------------------|
| `feat`, `fix`, `perf`, `docs` | A section each |
| `test`, `ci`, `chore`, `build`, `style`, `refactor` | Left out, unless marked as breaking |

### Why release-plz.yml calls release.yml

release-plz creates the tag with `GITHUB_TOKEN`, and GitHub starts no workflow for events made with that token, so the
tag starts nothing, which is why `release-plz.yml` calls `release.yml` itself. If release-plz is ever given a personal
or GitHub App token, the tag will start `release.yml` on its own, and the `binaries` job in `release-plz.yml` should
go. The tags release-plz creates through the API carry no signature.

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
module, and shows in colour what each failed build prints: the error and the explanation under it. Run it in a west
workspace with the Zephyr SDK, with the dtective to test first on the `PATH`:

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
