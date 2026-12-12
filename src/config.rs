//! The config file's `[zephyr]` table, the one part the model reads; the explorer reads the rest.

use std::path::{Path, PathBuf};
use std::{fs, io};

use anyhow::Context;
use etcetera::BaseStrategy;
use serde::Deserialize;

/// Overrides for paths otherwise found from the build directory.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Zephyr {
    pub base: Option<PathBuf>,
    pub workspace: Option<PathBuf>,
}

/// `config.toml` in `DTECTIVE_CONFIG_DIR` when that is set, as tests do on every system; else in
/// the user's config directory (XDG on Linux and macOS, AppData on Windows); None when there is
/// no home directory.
pub fn path() -> Option<PathBuf> {
    let set = std::env::var_os(format!("{}_CONFIG_DIR", crate::NAME.to_uppercase()));
    if let Some(dir) = set {
        return Some(PathBuf::from(dir).join("config.toml"));
    }
    let base = etcetera::choose_base_strategy().ok()?;
    Some(base.config_dir().join(crate::NAME).join("config.toml"))
}

/// The text of the config file at `path`; empty when there is none.
pub fn read(path: &Path) -> anyhow::Result<String> {
    match fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

impl Zephyr {
    /// The `[zephyr]` table of the file at `path`, whatever the other tables hold; a missing
    /// file or entry gives the default.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct File {
            zephyr: Zephyr,
        }
        let file: File =
            toml::from_str(&read(path)?).with_context(|| path.display().to_string())?;
        Ok(file.zephyr)
    }

    /// [`Zephyr::load`] on the file [`path`] names; defaults when there is no home directory.
    pub fn load_default() -> anyhow::Result<Self> {
        path().map_or_else(|| Ok(Self::default()), |p| Self::load(&p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other tables are the explorer's: a bad value or an unknown key there is not read.
    #[test]
    fn reads_only_the_zephyr_table() {
        let dir = std::env::temp_dir().join(format!(
            "{}-zephyr-only-{}",
            crate::NAME,
            std::process::id()
        ));
        let path = dir.join("config.toml");
        assert_eq!(Zephyr::load(&path).unwrap(), Zephyr::default());
        fs::create_dir_all(&dir).unwrap();
        let file = "stale = 1\n[colors]\nnode = \"nocolour\"\n[layout]\nold = 2\n[zephyr]\nbase = \"/z\"\n";
        fs::write(&path, file).unwrap();
        assert_eq!(
            Zephyr::load(&path).unwrap().base.as_deref(),
            Some(Path::new("/z"))
        );
        fs::write(&path, "[zephyr]\nbase = \"/z\"\nspeed = 1\n").unwrap();
        let msg = format!("{:#}", Zephyr::load(&path).unwrap_err());
        assert!(msg.contains("line 3") && msg.contains("speed"), "{msg}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
