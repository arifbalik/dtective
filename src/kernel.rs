//! Linux kernel build directory: discovery from a `.dtb` inside it, its source tree and arch.
//!
//! dtective reads what `make dtbs` left behind and never runs a build itself.

use std::fs;
use std::path::{Path, PathBuf};

/// What dtective needs to know about one kernel build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    /// The build directory: the one that holds `.config`, `O=` or the source tree itself.
    pub dir: PathBuf,
    /// The kernel source tree; `dir` for an in-tree build.
    pub source: PathBuf,
    /// `ARCH`, such as `arm` or `arm64`, as the `.config` header names it.
    pub arch: String,
}

/// The kernel build `dir` is, when it holds a kernel `.config` and no `CMakeCache.txt`.
pub fn at(dir: &Path) -> Option<Kernel> {
    if dir.join("CMakeCache.txt").exists() {
        return None;
    }
    // `# Linux/arm 7.3.9 Kernel Configuration`, near the top of every kernel `.config`.
    let config = fs::read_to_string(dir.join(".config")).ok()?;
    let header = config
        .lines()
        .take(8)
        .find_map(|l| l.strip_prefix("# Linux/"))?;
    let arch = header.split_whitespace().next()?.to_string();
    // `make O=` links the source tree as `source` and writes a Makefile that includes its own.
    let generated = fs::read_to_string(dir.join("Makefile")).ok().and_then(|m| {
        m.starts_with("# Automatically generated").then_some(())?;
        let line = m.lines().find_map(|l| l.strip_prefix("include "))?;
        Some(dir.join(line.trim().strip_suffix("/Makefile")?))
    });
    let source = (dunce::canonicalize(dir.join("source")).ok())
        .or(generated)
        .unwrap_or_else(|| dir.to_path_buf());
    let dir = dir.to_path_buf();
    Some(Kernel { dir, source, arch })
}

/// The kernel build that `dtb` lies in: its nearest ancestor that is one.
pub fn of(dtb: &Path) -> Option<Kernel> {
    dtb.ancestors().skip(1).find_map(at)
}

/// The devicetree blobs `make dtbs` built in `k`, in path order.
pub fn dtbs(k: &Kernel) -> Vec<PathBuf> {
    let dts = k.dir.join("arch").join(&k.arch).join("boot/dts");
    let mut out: Vec<PathBuf> = walkdir::WalkDir::new(dts)
        .into_iter()
        .flatten()
        .map(|e| e.into_path())
        .filter(|p| p.extension().is_some_and(|e| e == "dtb"))
        .collect();
    out.sort();
    out
}

/// The command that makes `target` in `k`, such as `dtbs`. Kbuild records neither `ARCH` nor the
/// compiler, and make without them configures the build again for the host's.
pub fn make(k: &Kernel, target: &str) -> String {
    let config = fs::read_to_string(k.dir.join(".config")).unwrap_or_default();
    let llvm = match config.lines().any(|l| l == "CONFIG_CC_IS_CLANG=y") {
        true => " LLVM=1",
        false => "",
    };
    let dir = crate::slashed(&k.dir);
    format!("make -C {dir} ARCH={}{llvm} {target}", k.arch)
}

/// The magic number a flattened devicetree starts with.
pub const MAGIC: [u8; 4] = [0xd0, 0x0d, 0xfe, 0xed];

/// Whether `path` is a flattened devicetree: a regular file that starts with [`MAGIC`].
pub fn is_blob(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; 4];
    // Not a FIFO or a device, which would block the read.
    let mut read = || fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic));
    path.is_file() && read().is_ok() && magic == MAGIC
}

/// The kernel build tests read: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`;
/// `None`, with a note, when it is not there.
#[doc(hidden)]
pub fn linux_build() -> Option<PathBuf> {
    let set = std::env::var_os("DTECTIVE_LINUX_BUILD").filter(|v| !v.is_empty());
    let home =
        || Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"));
    let dir = set.map(PathBuf::from).or_else(home)?;
    if !dir.join(".config").is_file() {
        eprintln!("skipped: no kernel build at {}", dir.display());
        return None;
    }
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::tests::scratch;

    const CONFIG: &str = "#\n# Automatically generated file; DO NOT EDIT.\n\
                          # Linux/arm 6.12.0 Kernel Configuration\n#\nCONFIG_ARM=y\n";

    /// An `O=` build finds its source through the `source` link, else its Makefile; an in-tree
    /// build is its own source. A Zephyr build's `.config` is not a kernel's.
    #[test]
    fn discovery() {
        let ws = dunce::canonicalize(scratch("discovery")).unwrap();
        let (src, out) = (ws.join("linux"), ws.join("out"));
        let st = out.join("arch/arm/boot/dts/st");
        fs::create_dir_all(&st).unwrap();
        fs::create_dir_all(&src).unwrap();
        fs::write(out.join(".config"), CONFIG).unwrap();
        let makefile = format!(
            "# Automatically generated\ninclude {}/Makefile\n",
            src.display()
        );
        fs::write(out.join("Makefile"), makefile).unwrap();
        for b in ["b.dtb", "a.dtb"] {
            fs::write(st.join(b), MAGIC).unwrap();
        }
        fs::write(st.join(".a.dtb.dts.tmp"), "").unwrap();
        let dtb = st.join("a.dtb");
        let want = Kernel {
            dir: out.clone(),
            source: src.clone(),
            arch: "arm".into(),
        };
        assert_eq!(of(&dtb), Some(want.clone()));
        assert_eq!(dtbs(&want), [dtb.clone(), st.join("b.dtb")]);
        assert!(is_blob(&dtb) && !is_blob(&st.join(".a.dtb.dts.tmp")) && !is_blob(&ws));
        #[cfg(unix)]
        {
            let elsewhere = ws.join("elsewhere");
            fs::create_dir_all(&elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, out.join("source")).unwrap();
            assert_eq!(at(&out).unwrap().source, elsewhere);
        }
        // In tree: no generated Makefile, no link.
        fs::write(src.join(".config"), CONFIG).unwrap();
        fs::write(
            src.join("Makefile"),
            "include $(srctree)/arch/$(SRCARCH)/Makefile\n",
        )
        .unwrap();
        assert_eq!(at(&src).unwrap().source, src);
        // A Zephyr build's `zephyr/.config`, and a dtb with no build around it.
        let zephyr = ws.join("zephyr/build");
        fs::create_dir_all(zephyr.join("zephyr")).unwrap();
        fs::write(zephyr.join("zephyr/.config"), "CONFIG_BOARD=\"x\"\n").unwrap();
        fs::write(zephyr.join("CMakeCache.txt"), "").unwrap();
        fs::write(zephyr.join("zephyr/zephyr.dtb"), MAGIC).unwrap();
        assert_eq!(of(&zephyr.join("zephyr/zephyr.dtb")), None);
        fs::write(zephyr.join(".config"), CONFIG).unwrap();
        assert_eq!(at(&zephyr), None);
        fs::remove_dir_all(&ws).unwrap();
    }

    /// The fixture build: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`.
    #[test]
    fn real_kernel_build() {
        let Some(dir) = linux_build() else {
            return;
        };
        let k = at(&dir).unwrap();
        assert!(k.source.join("Kconfig").is_file(), "{}", k.source.display());
        let all = dtbs(&k);
        let first = all.first().expect("make dtbs has run");
        assert_eq!(of(first).as_ref(), Some(&k));
        assert!(is_blob(first));
    }
}
