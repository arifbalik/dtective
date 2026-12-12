# AGENTS.md

dtective is a terminal devicetree explorer for Zephyr builds. README.md describes what it does and how it is used.

If `local/AGENTS.local.md` exists, read it first: it names the maintainer's plan, the real builds to test on and
the work in progress.

## Shape

- `src/*.rs` (except `main.rs`, `lsp.rs` and `tui*`) is the model: parsing, bindings, checks, build data, Kconfig,
  usage, log decoding. It holds no terminal code, because the language server reuses it. `project.rs` loads a build
  and runs the checks; `report.rs` turns it into the serializable reports that every interface shows.
- `src/tui.rs` and `src/tui/` are the interface: they lay the reports out and colour them, and `src/tui/text.rs`
  prints the same lines for the command line in `src/main.rs`, coloured only on a terminal. One action table in
  `src/tui/palette.rs` drives the command palette, the `?` help, the footer and the key dispatch; a new action is
  a new row there.
- `src/lsp.rs` is `dtective lsp`, the language server for editors. It shows the same reports and never builds.
- The program name lives only in `Cargo.toml` and reaches code as `dtective::NAME`.

## Least code

Every change takes the smallest route, in this order: delete code, use std or a crate already in `Cargo.toml`,
add a well-kept crate, write new code. Report net line counts. A change that adds code without a felt gain for
the user is dropped.

## Done

A change is done when all of these pass:

1. `cargo test`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo fmt --check`
4. `cargo test gallery::gallery -- --ignored`, which writes `target/gallery.html` with every block rendered.
   Open it and look at the tiles your change touches: how text reads matters as much as whether it is right.

Tests that need a Zephyr workspace take it from `DTECTIVE_WORKSPACE`, else `~/Work`, and skip without one. Drive
the real binary in a detached tmux session with its own socket (`tmux -L <name>`) and `capture-pane`. Write only
into temporary copies: real Zephyr trees and build directories stay untouched, and serial ports stay closed
unless the maintainer asks for a board test.

## Design changes

A change to how a block looks or how keys work starts as a static mockup the maintainer approves; code follows
the approved look.

Each fact appears once, in the block that owns it: the binding file belongs to Files, the driver to Context, and
so on. Panels leave out what holds for every node, such as requiring `/` or the parent the tree already shows.

## Commits and docs

- Commits are signed and follow Conventional Commits (`type(scope): description`). The message carries no test
  status. A commit an AI helped write ends with `Assisted-by: Claude:<model>` and `Co-authored-by: Claude
  <noreply@anthropic.com>`. Pushing waits for the maintainer.
- Docs speak of "dtective", in full sentences, with prose lines of at most 120 columns, plain punctuation (commas
  and colons, no dashes or arrows in prose) and no bold labels. Run user-facing prose through a humanizer pass.
