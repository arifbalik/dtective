//! Runs `dtective lsp` for devicetree files and C. Zed itself applies the `lsp.dtective`
//! settings: `binary.path` with `binary.arguments` (`["lsp"]`) replaces the command below.

use zed_extension_api::{self as zed, LanguageServerId, Result, Worktree};

struct Dtective;

impl zed::Extension for Dtective {
    fn new() -> Self {
        Dtective
    }

    fn language_server_command(
        &mut self,
        _: &LanguageServerId,
        wt: &Worktree,
    ) -> Result<zed::Command> {
        let command = wt
            .which("dtective")
            .ok_or("dtective is not on PATH; set lsp.dtective.binary.path")?;
        Ok(zed::Command {
            command,
            args: vec!["lsp".into()],
            env: wt.shell_env(),
        })
    }
}

zed::register_extension!(Dtective);
