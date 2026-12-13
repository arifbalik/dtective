# Contributing

Thanks for helping with dtective. This page says how to report a problem and how to send a change.

## Reporting a problem

Open an issue on GitHub. For a wrong or missing explanation, name the Zephyr version, the board and the
`west build` command, and paste the error dtective printed or a screenshot of the block. If you can share the build,
attach `zephyr/zephyr.dts`, `zephyr/.config` and the overlay you changed; dtective reads mostly these.

A crash prints its location. Paste that too, with the output of `dtective --version`.

## Sending a change

1. Open an issue first for anything larger than a small fix, so we can agree on the shape before you write code.
   A change to how a block looks or how keys work starts as a static mockup, and code follows the look we agree on.
2. Build dtective from source as [docs/install.md](docs/install.md) describes, and read [AGENTS.md](AGENTS.md). It
   applies to people as much as to AI tools: it covers where code goes, why the smallest change wins and when a
   change is done.
3. Run the four checks of AGENTS.md before you push:

   ```sh
   cargo test
   cargo clippy --all-targets -- -D warnings
   cargo fmt --check
   cargo test gallery::gallery -- --ignored
   ```

   The last one writes `target/gallery.html`. Open it and look at the blocks your change touches.
4. Open a pull request against `main`. Say what the user sees change and how you checked it, and give the net line
   count.

Tests that need Zephyr look for a west workspace in `DTECTIVE_WORKSPACE`, else in `~/Work`, and skip without one, so
`cargo test` passes on a machine without Zephyr. A test that runs dtective on a real build works on a temporary copy
of it, so your Zephyr tree and build directories stay as they were.

## Commits

Commits are signed and follow [Conventional Commits](https://www.conventionalcommits.org), as in
`fix(build): read GCC's backslash escapes in Windows depfiles`. The type decides whether the change reaches the
changelog, see [docs/maintaining.md](docs/maintaining.md#what-reaches-the-changelog). Keep test results out of the
message.

If an AI tool helped write a commit, end the message with:

```text
Assisted-by: <tool>:<model>
Co-authored-by: <tool> <its address>
```

## Docs

A change that users notice updates the doc that describes it: [README.md](README.md) for the overview and
[docs](docs) for the details. Docs say "dtective", use full sentences and plain punctuation (commas and colons, no
dashes or arrows in prose) and keep prose lines to 120 columns. A fact lives on one page, and the others link to it.

## Licence

dtective is licensed under Apache-2.0. Whatever you contribute is licensed the same way, see [LICENSE](LICENSE).
