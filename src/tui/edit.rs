//! `f`: the fix of a problem written into the application's overlay, in an override block for
//! its node.

use std::fs;
use std::path::Path;

use dtective::{build, fix};

use super::App;

impl App {
    /// `f`: the fix of the worst problem on the text cursor's line that has one, written to the
    /// application's overlay, created when there is none, and the tree read again.
    pub(super) fn apply_fix(&mut self) {
        let (Some(p), Some(b)) = (self.cursor_problem(true), self.p.build()) else {
            self.status = match self.p.build() {
                Some(_) => "no fix to write on this line".into(),
                None if !self.p.zephyr() => "fixes are Zephyr only".into(),
                None => "fixes go to the application's overlay: open a build".into(),
            };
            return;
        };
        let overlay = build::edit_overlay(b);
        if !build::in_app(b, &overlay) {
            return self.status = format!(
                "the fix would go to {}, outside the application: nothing written",
                dtective::slashed(&overlay)
            );
        }
        let Ok(old) = read_text(&overlay) else {
            return self.status = format!(
                "cannot read {}: nothing written",
                dtective::slashed(&overlay)
            );
        };
        let text = (p.edit.as_ref()).and_then(|e| fix::fixed(&self.p.merged, &p.node, e, &old));
        let (fresh, file) = (!overlay.exists(), self.p.rel(&overlay));
        let Some(text) = text else {
            return self.status =
                format!("nothing written: {file} has a syntax error or holds the fix already");
        };
        let written = write(&overlay, &text);
        self.reload();
        self.status = match (written, fresh) {
            (Err(e), _) => format!("cannot write {file}: {e}"),
            (Ok(()), true) => format!("fixed in {file}, a new overlay: configure the build again"),
            (Ok(()), false) => format!("fixed in {file}: rebuild to see it in the merged text"),
        };
    }
}

/// `text` written to `file`, its directory made when missing, through a new file next to it renamed
/// over it, so a failed write leaves the old text whole. A symlink's target is written.
fn write(file: &Path, text: &str) -> std::io::Result<()> {
    let mut file = file.to_path_buf();
    // As fs::write: through each link, to a target that may not exist yet.
    for _ in 0..40 {
        let Ok(to) = fs::read_link(&file) else { break };
        file = file.parent().unwrap_or(Path::new(".")).join(to);
    }
    let dir = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let new = dir.join(format!(".{name}.{}-new", dtective::NAME));
    fs::write(&new, text)?;
    if let Ok(m) = fs::metadata(&file) {
        fs::set_permissions(&new, m.permissions())?;
    }
    fs::rename(&new, &file).inspect_err(|_| drop(fs::remove_file(&new)))
}

/// The text of `file`, empty when there is no such file yet.
fn read_text(file: &Path) -> std::io::Result<String> {
    match fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The overlay is replaced whole, a plain file as well as, on Unix, the target of a symlink,
    /// with no file left over.
    #[test]
    fn write_replaces_the_target() {
        let dir = std::env::temp_dir().join(format!(
            "{}-edit-write-{}",
            dtective::NAME,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("real.overlay"), "old\n").unwrap();
        write(&dir.join("real.overlay"), "mid\n").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("real.overlay")).unwrap(),
            "mid\n"
        );
        write(&dir.join("boards/b.overlay"), "b\n").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("boards/b.overlay")).unwrap(),
            "b\n"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("real.overlay"), dir.join("app.overlay")).unwrap();
            write(&dir.join("app.overlay"), "new\n").unwrap();
            assert_eq!(
                fs::read_to_string(dir.join("real.overlay")).unwrap(),
                "new\n"
            );
            assert!(
                fs::symlink_metadata(dir.join("app.overlay"))
                    .unwrap()
                    .is_symlink()
            );
            // A link to a file not there yet makes the file and stays a link.
            std::os::unix::fs::symlink("gone.overlay", dir.join("new.overlay")).unwrap();
            write(&dir.join("new.overlay"), "n\n").unwrap();
            assert_eq!(fs::read_to_string(dir.join("gone.overlay")).unwrap(), "n\n");
            assert!(
                fs::symlink_metadata(dir.join("new.overlay"))
                    .unwrap()
                    .is_symlink()
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 5);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
