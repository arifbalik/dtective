//! dtective model: everything except the TUI, so a language server can reuse it.

pub mod api;
pub mod binding;
pub mod blob;
pub mod build;
pub mod check;
pub mod config;
pub mod conflict;
pub mod dmesg;
pub mod dtc;
pub mod effect;
pub mod explain;
pub mod fix;
pub mod kconfig;
pub mod kernel;
pub mod kind;
pub mod linux_binding;
pub mod linux_drivers;
pub mod linux_used;
pub mod live;
pub mod pin;
pub mod project;
pub mod report;
pub mod schema;
pub mod source;
pub mod tooling;
pub mod usage;

/// The program name, kept in one place (the crate name).
pub const NAME: &str = env!("CARGO_PKG_NAME");

/// `p` as dtective prints it: with `/` between its parts on every system, as CMake and Zephyr
/// write paths on Windows too.
pub fn slashed(p: &std::path::Path) -> String {
    p.display()
        .to_string()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// The workspace directory of the maintainer's test build `name`, such as `tsc` or
/// `big/<board>`: the one place that holds the prefix those directories were made with.
#[doc(hidden)]
pub fn build_dir(name: &str) -> String {
    format!("dtscope-{name}")
}

/// The west workspace (`DTECTIVE_WORKSPACE`, else `~/Work`) and its build `big/<name>`;
/// `None`, with a note, when the build is missing.
#[cfg(test)]
pub(crate) fn big_build(name: &str) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    build_in(&format!("big/{name}"))
}

/// The west workspace tests read real builds from: `DTECTIVE_WORKSPACE`, else `~/Work`; `None`
/// when it holds no Zephyr tree, said once per test binary on stderr, which tests do not capture.
///
/// # Panics
///
/// When `DTECTIVE_WORKSPACE` is set but holds no Zephyr tree.
#[doc(hidden)]
pub fn workspace() -> Option<std::path::PathBuf> {
    // An empty value, as `DTECTIVE_WORKSPACE= cargo test` leaves it, counts as unset.
    let set = std::env::var_os("DTECTIVE_WORKSPACE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let ws = (set.clone())
        .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join("Work")))
        .filter(|w| w.join("zephyr/dts/bindings").is_dir());
    if let (None, Some(set)) = (&ws, set) {
        panic!(
            "DTECTIVE_WORKSPACE is {}, which holds no zephyr/dts/bindings",
            set.display()
        );
    }
    static SKIPPED: std::sync::Once = std::sync::Once::new();
    if ws.is_none() {
        SKIPPED.call_once(|| {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Tests that need a Zephyr workspace are skipped: set DTECTIVE_WORKSPACE to a west \
                 workspace, or put one at ~/Work."
            );
        });
    }
    ws
}

/// `dir` in the workspace, such as `zephyr/dts/bindings`; `None`, with a note, when it is missing.
#[cfg(test)]
pub(crate) fn workspace_dir(dir: &str) -> Option<std::path::PathBuf> {
    let path = workspace()?.join(dir);
    if !path.is_dir() {
        eprintln!("skipped: no {}", path.display());
        return None;
    }
    Some(path)
}

/// The west workspace and its test build `dir` (see [`build_dir`]); `None`, with a note, when it is missing.
#[cfg(test)]
pub(crate) fn build_in(dir: &str) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let ws = workspace()?;
    let build = ws.join(build_dir(dir));
    if !build.join("zephyr/zephyr.dts").exists() {
        eprintln!("skipped: no build at {}", build.display());
        return None;
    }
    Some((ws, build))
}
