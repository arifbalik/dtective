//! Kernel builds: a board's devicetree as dtc prints it with `-T -T`, every node and property
//! followed by a `/* file:line:col-line:col */` comment naming its source.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::source::{self, Doc, Node};

/// Why [`annotated`] gave no text. The caller shows the blob instead and says this in one line.
#[derive(Debug)]
pub enum NoOrigins {
    /// The build directory is not there.
    Build(PathBuf),
    /// The preprocessed source dtc reads, `.<board>.dtb.dts.tmp` next to the dtb, is not there.
    Preprocessed(PathBuf),
    /// Neither the build's `scripts/dtc/dtc` nor `dtc` on PATH.
    Dtc,
    /// dtc ran and failed, as one too old for `-T` does: the program and its first error line.
    Failed(PathBuf, String),
    /// fdtoverlay built the dtb from the base dtb given and overlays, so it has no source.
    Overlays(PathBuf),
}

impl fmt::Display for NoOrigins {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Build(p) => write!(f, "no build directory {}", p.display()),
            Self::Preprocessed(p) => write!(f, "{} is missing", p.display()),
            Self::Dtc => write!(f, "no dtc in the O-dir or on PATH"),
            Self::Failed(p, e) => write!(f, "{} failed: {e}", p.display()),
            Self::Overlays(p) => {
                write!(f, "fdtoverlay built it from {} and overlays", p.display())
            }
        }
    }
}

impl std::error::Error for NoOrigins {}

/// dtc's annotated output for `dtb` in the kernel build `build`, read from the preprocessed source
/// next to it with the build's `scripts/dtc/dtc`, else `dtc` on PATH. dtc runs in `build`, where
/// make ran, so relative paths in the preprocessor's line markers still lead to their files. It
/// gets the flags Kbuild gave it for this dtb, read from `.<board>.dtb.cmd`: the include paths
/// for `/include/` and `-@`. Without that file it gets the two include paths Kbuild always
/// passes, the dts's own directory in `source`, the kernel tree, and its include-prefixes.
pub fn annotated(dtb: &Path, build: &Path, source: &Path) -> Result<String, NoOrigins> {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.into());
    let (dtb, build, source) = (abs(dtb), abs(build), abs(source));
    if !build.is_dir() {
        return Err(NoOrigins::Build(build));
    }
    if let Some(base) = base(&dtb, &build) {
        return Err(NoOrigins::Overlays(base));
    }
    let tmp = preprocessed(&dtb);
    if !tmp.is_file() {
        return Err(NoOrigins::Preprocessed(tmp));
    }
    let dtc = program(&build);
    let mut run = Command::new(&dtc);
    run.current_dir(&build)
        .args(["-q", "-I", "dts", "-O", "dts", "-T", "-T"]);
    for dir in includes(&dtb, &build, &source) {
        run.arg("-i").arg(dir);
    }
    if kbuild(&dtb, &build).is_some_and(|k| k.split_whitespace().any(|a| a == "-@")) {
        run.arg("-@");
    }
    let out = run.arg(&tmp).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => NoOrigins::Dtc,
        _ => NoOrigins::Failed(dtc.clone(), e.to_string()),
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        return Err(NoOrigins::Failed(dtc, line.trim().to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The directories dtc looks in for a file that `/include/` names, after the including file's
/// own: those Kbuild gave it for `dtb` with `-i`, relative to `build`, else the two Kbuild always
/// gives, the dts's own directory in `source` and its include-prefixes.
fn includes(dtb: &Path, build: &Path, source: &Path) -> Vec<PathBuf> {
    if let Some(kbuild) = kbuild(dtb, build) {
        let dirs = kbuild
            .split_whitespace()
            .filter_map(|a| a.strip_prefix("-i"));
        return dirs.map(|d| build.join(d)).collect();
    }
    let dir = dtb.parent().and_then(|d| d.strip_prefix(build).ok());
    let dts = dir.map(|d| source.join(d));
    dts.into_iter()
        .chain([source.join("scripts/dtc/include-prefixes")])
        .collect()
}

/// `text`, the preprocessed source of `dtb`, with each file dtc's own `/include/` reads put in
/// place of that line between line markers, as the preprocessor puts a `#include`, so that its
/// blocks are layers too. dtc looks for the file beside the one it reads, the preprocessed source
/// in `build` or an included file, then in [`includes`]; a file it cannot find stays out.
pub fn include(text: &str, dtb: &Path, build: &Path, source: &Path) -> String {
    let mut out = String::new();
    let dirs = includes(dtb, build, source);
    splice(text, &preprocessed(dtb), &dirs, &mut out, 0);
    out
}

fn splice(text: &str, file: &Path, dirs: &[PathBuf], out: &mut String, depth: usize) {
    let own = file.parent().map(Path::to_path_buf);
    // The file and line of the row at hand, as the line markers give them, to come back to.
    let (mut at, mut line) = (file.to_string_lossy().into_owned(), 1);
    for l in text.lines() {
        let name = l.trim().strip_prefix("/include/").map(str::trim_start);
        let name = name.and_then(|n| source::quoted(n.strip_prefix('"')?));
        let found = name.filter(|_| depth < 32).and_then(|n| {
            let p = own
                .iter()
                .chain(dirs)
                .map(|d| d.join(&n))
                .find(|p| p.is_file())?;
            Some((std::fs::read_to_string(&p).ok()?, p))
        });
        if let Some((text, p)) = found {
            out.push_str(&format!("# 1 {:?}\n", p.to_string_lossy()));
            splice(&text, &p, dirs, out, depth + 1);
            line += 1;
            out.push_str(&format!("# {line} {at:?}\n"));
            continue;
        }
        match source::marker(l) {
            Some((n, f)) => (at, line) = (f, n),
            None => line += 1,
        }
        out.push_str(l);
        out.push('\n');
    }
}

/// The preprocessed source Kbuild leaves next to `dtb`: `.<name>.dts.tmp`, each comma in the
/// name made an underscore.
pub fn preprocessed(dtb: &Path) -> PathBuf {
    let name = dtb.file_name().unwrap_or_default().to_string_lossy();
    dtb.with_file_name(format!(".{}.dts.tmp", name.replace(',', "_")))
}

/// The build's own `scripts/dtc/dtc`, else dtc on PATH.
fn program(build: &Path) -> PathBuf {
    let own = build.join("scripts/dtc/dtc");
    if own.is_file() { own } else { "dtc".into() }
}

/// The command Kbuild ran for `dtb`, the first line of its `.<name>.cmd` file.
fn cmd(dtb: &Path) -> Option<String> {
    let name = dtb.file_name()?.to_string_lossy();
    let cmd = std::fs::read_to_string(dtb.with_file_name(format!(".{name}.cmd"))).ok()?;
    cmd.lines().next().map(String::from)
}

/// The base dtb in `build` that fdtoverlay applied overlays to, when it built `dtb`: the one after
/// `-i`.
pub fn base(dtb: &Path, build: &Path) -> Option<PathBuf> {
    let cmd = cmd(dtb).filter(|c| c.contains("scripts/dtc/fdtoverlay "))?;
    let mut args = cmd.split_whitespace().skip_while(|a| *a != "-i");
    args.nth(1).map(|b| build.join(b))
}

/// The dtc command Kbuild ran for `dtb`, or for the first base of a dtb fdtoverlay built, through
/// a few bases that fdtoverlay built too.
fn kbuild(dtb: &Path, build: &Path) -> Option<String> {
    let bases = std::iter::successors(Some(dtb.to_path_buf()), |d| base(d, build));
    let cmd = cmd(&bases.take(8).last()?)?;
    let dtc = cmd.split(" ; ").find(|c| c.contains("scripts/dtc/dtc "));
    dtc.map(String::from)
}

/// The dtc to check `dtb` of the kernel build `build` with, as Kbuild ran it: the build's
/// `scripts/dtc/dtc`, else dtc on PATH, and the warning flags (`-W`, `-E`) Kbuild gave it for
/// this dtb, or for the base of one fdtoverlay built, none without its .cmd file.
pub fn checker(dtb: &Path, build: &Path) -> (PathBuf, Vec<String>) {
    let kbuild = kbuild(dtb, build).unwrap_or_default();
    let mut args = kbuild.split_whitespace();
    let mut flags = Vec::new();
    while let Some(a) = args.next() {
        if a.starts_with("-W") || a.starts_with("-E") {
            flags.push(a.to_string());
            // `-E name`, as well as `-Ename`.
            if a.len() == 2 {
                flags.extend(args.next().map(String::from));
            }
        }
    }
    (program(build), flags)
}

/// Parse dtc's annotated output. Each origin becomes an absolute file: a relative path is taken
/// from `build`, the directory dtc and the preprocessor ran in, and links such as
/// `scripts/dtc/include-prefixes` are resolved to the file in the kernel tree.
pub fn read(text: &str, build: &Path) -> Doc {
    let mut doc = source::parse(text);
    let mut done = HashMap::new();
    for n in &mut doc.nodes {
        resolve(n, build, &mut done);
    }
    doc
}

fn resolve(n: &mut Node, base: &Path, done: &mut HashMap<PathBuf, PathBuf>) {
    let props = n.props.iter_mut().filter_map(|p| p.origin.as_mut());
    for o in n.origin.iter_mut().chain(props) {
        let file = done.entry(o.file.clone()).or_insert_with_key(|f| {
            let p = base.join(f);
            dunce::canonicalize(&p).unwrap_or(p)
        });
        o.file.clone_from(file);
    }
    for c in &mut n.children {
        resolve(c, base, done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const DIR: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/linux/dtc-origins"
    );

    /// Every node and property has an origin whose source line holds its name, except the
    /// `phandle` properties dtc makes itself (`<no-file>:<no-line>`). Returns how many it checked.
    fn check(doc: &Doc) -> usize {
        let mut lines: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut checked = 0;
        for n in doc.walk() {
            let base = n.name.split('@').next().unwrap();
            let props = n.props.iter().filter(|p| p.name != "phandle");
            let named = props.map(|p| (p.name.as_str(), &p.origin));
            for (name, origin) in [(base, &n.origin)].into_iter().chain(named) {
                let o = origin
                    .as_ref()
                    .unwrap_or_else(|| panic!("{} {name}", n.path));
                assert!(o.file.is_absolute(), "{}", o.file.display());
                let file = lines.entry(o.file.clone()).or_insert_with(|| {
                    let text = fs::read_to_string(&o.file).unwrap();
                    text.lines().map(String::from).collect()
                });
                let line = &file[o.line - 1];
                // The name as a whole word: `reg` is not found in `reg-names = ...`.
                let word = |c: char| c.is_alphanumeric() || "-_,.+?#/".contains(c);
                let mut words = line.split(|c| !word(c));
                assert!(
                    words.any(|w| w == name),
                    "{}: {name} not in {line:?}",
                    n.path
                );
                checked += 1;
            }
        }
        checked
    }

    #[test]
    fn mp135_origins_name_their_source_lines() {
        let text = fs::read_to_string(Path::new(DIR).join("stm32mp135f-dk.annotated.dts")).unwrap();
        let doc = read(&text, Path::new(DIR));
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        // As in the dtb: 378 nodes, 1724 properties, 107 of them phandles dtc added.
        assert_eq!(doc.walk().count(), 378);
        assert_eq!(doc.walk().map(|n| n.props.len()).sum::<usize>(), 1724);
        assert_eq!(check(&doc), 378 + 1724 - 107);

        let wdt = doc.find_label("iwdg2").unwrap();
        let at = |file: &str, line| {
            Some(source::Origin {
                file: dunce::canonicalize(Path::new(DIR).join(file)).unwrap(),
                line,
            })
        };
        assert_eq!(wdt.origin, at("stm32mp131.dtsi", 1125));
        assert_eq!(
            wdt.prop("status").unwrap().origin,
            at("stm32mp135f-dk.dts", 391)
        );
        assert_eq!(doc.nodes[0].origin, at("stm32mp131.dtsi", 11));
    }

    /// The real build: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`.
    #[test]
    fn mp135_build_runs_dtc() {
        let build = std::env::var_os("DTECTIVE_LINUX_BUILD")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"))
            });
        let Some(build) = build.filter(|b| b.join(".config").is_file()) else {
            eprintln!("no kernel build: set DTECTIVE_LINUX_BUILD");
            return;
        };
        let source = dunce::canonicalize(build.join("source")).unwrap_or(build.clone());
        let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
        let text = match annotated(&dtb, &build, &source) {
            Err(NoOrigins::Dtc) => return eprintln!("no dtc"),
            r => r.unwrap(),
        };
        let doc = read(&text, &build);
        assert!(doc.errors.is_empty(), "{:?}", doc.errors);
        assert!(check(&doc) >= 30);
    }

    /// dtc on PATH, on a small source: a node from an include, a property its label overrides
    /// and one deleted. The node keeps its definition, the property its last write.
    #[test]
    fn dtc_on_path_gives_definitions_and_last_writes() {
        let dir = std::env::temp_dir().join(format!("{}-dtc-{}", crate::NAME, std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dir = dunce::canonicalize(dir).unwrap();
        let base = "/ {\n\tuart: serial@1000 {\n\t\treg = <0x1000 0x100>;\n\t\t\
                    status = \"disabled\";\n\t\tgone;\n\t};\n};\n";
        fs::write(dir.join("base.dtsi"), base).unwrap();
        let board = "/dts-v1/;\n/include/ \"base.dtsi\"\n\
                     &uart {\n\tstatus = \"okay\";\n\t/delete-property/ gone;\n};\n";
        fs::write(dir.join(".board.dtb.dts.tmp"), board).unwrap();
        let text = annotated(&dir.join("board.dtb"), &dir, &dir);
        let doc = text.as_ref().ok().map(|t| read(t, &dir));
        fs::remove_dir_all(&dir).unwrap();
        let doc = match (text, doc) {
            (Err(NoOrigins::Dtc), _) => return eprintln!("no dtc"),
            (r, doc) => doc.unwrap_or_else(|| panic!("{}", r.unwrap_err())),
        };
        let at = |file: &str, line| {
            let file = dir.join(file);
            Some(source::Origin { file, line })
        };
        let uart = doc.find_label("uart").unwrap();
        assert_eq!(uart.origin, at("base.dtsi", 2));
        assert_eq!(uart.prop("reg").unwrap().origin, at("base.dtsi", 3));
        assert_eq!(
            uart.prop("status").unwrap().origin,
            at(".board.dtb.dts.tmp", 4)
        );
        assert!(uart.prop("gone").is_none());
    }

    /// The dtc run, with a script standing in for the build's dtc that prints its arguments. The
    /// paths given are relative, to the crate where tests run, and one has a space.
    #[cfg(unix)]
    #[test]
    fn dtc_gets_kbuild_flags_and_errors_name_what_is_missing() {
        use std::os::unix::fs::PermissionsExt;
        let rel = PathBuf::from(format!("target/{}-dtc-{}", crate::NAME, std::process::id()));
        let root = std::path::absolute(&rel).unwrap();
        let _ = fs::remove_dir_all(&root);
        let (build, src) = (root.join("my build"), root.join("src"));
        let dts = build.join("arch/arm/boot/dts/st");
        fs::create_dir_all(build.join("scripts/dtc")).unwrap();
        fs::create_dir_all(&dts).unwrap();
        let own = build.join("scripts/dtc/dtc");
        let dtb = rel.join("my build/arch/arm/boot/dts/st/a,b.dtb");
        let (rbuild, rsrc) = (rel.join("my build"), rel.join("src"));
        // Written once: a script written while another test forks can stay busy for a moment.
        let fail = "echo; echo 'FATAL ERROR: no' >&2; echo more >&2; exit 1";
        let script = format!("#!/bin/sh\n[ -e \"$0.fail\" ] && {{ {fail}; }}\necho \"$@\"\n");
        fs::write(&own, script).unwrap();
        fs::set_permissions(&own, fs::Permissions::from_mode(0o755)).unwrap();
        let run = || loop {
            match annotated(&dtb, &rbuild, &rsrc) {
                Err(NoOrigins::Failed(_, e)) if e.contains("busy") => std::thread::yield_now(),
                r => break r,
            }
        };
        let tmp = dts.join(".a_b.dtb.dts.tmp");
        let missing = run().unwrap_err();
        assert!(
            matches!(&missing, NoOrigins::Preprocessed(p) if *p == tmp),
            "{missing}"
        );
        fs::write(&tmp, "").unwrap();

        // The flags Kbuild gave dtc for this dtb, as the .cmd file holds them.
        let cmd = "savedcmd_a,b.dtb := cpp -o t a.dts ; ./scripts/dtc/dtc -o a,b.dtb -b 0 \
            -i/k/dts/st/ -i/k/inc -Wno-x -E y -@ -d d t ; cat d > e\nsource_a,b.dtb := a.dts\n";
        fs::write(dts.join(".a,b.dtb.cmd"), cmd).unwrap();
        let args = format!(
            "-q -I dts -O dts -T -T -i /k/dts/st/ -i /k/inc -@ {}\n",
            tmp.display()
        );
        assert_eq!(run().unwrap(), args);
        // And its warning flags, to check the tree with.
        let flags = ["-Wno-x", "-E", "y"].map(String::from).to_vec();
        assert_eq!(checker(&dtb, &build), (own.clone(), flags.clone()));
        // A dtb fdtoverlay built has no source, and is checked with the flags of its base, also
        // when the base was built on another.
        let composed = rel.join("my build/arch/arm/boot/dts/st/c.dtb");
        for (dtb, base) in [("c", "d"), ("d", "a,b")] {
            let over = format!(
                "savedcmd_{dtb}.dtb := ./scripts/dtc/fdtoverlay -o arch/arm/boot/dts/st/{dtb}.dtb \
                 -i arch/arm/boot/dts/st/{base}.dtb arch/arm/boot/dts/st/o.dtbo\n"
            );
            fs::write(dts.join(format!(".{dtb}.dtb.cmd")), over).unwrap();
        }
        assert_eq!(checker(&composed, &build), (own.clone(), flags));
        let err = annotated(&composed, &rbuild, &rsrc).unwrap_err();
        let base = dts.join("d.dtb");
        assert!(
            matches!(&err, NoOrigins::Overlays(p) if *p == base),
            "{err}"
        );

        // Without it, the two include paths Kbuild always gives.
        fs::remove_file(dts.join(".a,b.dtb.cmd")).unwrap();
        let args = format!(
            "-q -I dts -O dts -T -T -i {} -i {} {}\n",
            src.join("arch/arm/boot/dts/st").display(),
            src.join("scripts/dtc/include-prefixes").display(),
            tmp.display()
        );
        assert_eq!(run().unwrap(), args);

        fs::write(build.join("scripts/dtc/dtc.fail"), "").unwrap();
        let failed = run().unwrap_err();
        assert!(matches!(&failed, NoOrigins::Failed(p, e) if *p == own && e == "FATAL ERROR: no"));
        let gone = root.join("gone");
        let err = annotated(&gone.join("a.dtb"), &gone, &src).unwrap_err();
        assert!(matches!(&err, NoOrigins::Build(p) if *p == gone), "{err}");
        fs::remove_dir_all(&root).unwrap();
    }

    /// A file dtc's `/include/` reads, found in the dts's directory of the kernel tree, and one it
    /// includes beside itself, are layers with their own lines; the rows after an include keep
    /// theirs.
    #[test]
    fn dtc_includes_are_layers() {
        let root = std::path::absolute(format!(
            "target/{}-incl-{}",
            crate::NAME,
            std::process::id()
        ));
        let root = root.unwrap();
        let (build, src) = (root.join("build"), root.join("src"));
        let (out, dts) = (
            build.join("arch/arm/boot/dts"),
            src.join("arch/arm/boot/dts"),
        );
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(dts.join("sub")).unwrap();
        let common = "/ {\n\tpmic {\n\t\treg = <1>;\n\t};\n\t/include/ \"sub/clk.dtsi\"\n};\n";
        fs::write(dts.join("common.dtsi"), common).unwrap();
        fs::write(dts.join("sub/clk.dtsi"), "clk {\n\tx;\n};\n").unwrap();
        let tmp = "# 1 \"/k/b.dts\"\n/dts-v1/;\n/include/ \"common.dtsi\"\n&{/pmic} {\n\ty;\n};\n";
        let text = include(tmp, &out.join("b.dtb"), &build, &src);
        fs::remove_dir_all(&root).unwrap();
        let built = source::Built::new(&text, Path::new("b.dtb"));
        assert!(built.doc.errors.is_empty(), "{:?}", built.doc.errors);
        let merged = source::parse("/ { pmic { reg = <1>; y; }; clk { x; }; };");
        let seen = |path| {
            let layers = built.layers(&merged, path);
            let at = layers
                .iter()
                .flat_map(|l| &l.props)
                .map(|p| p.origin.clone().unwrap());
            at.map(|o| (o.file, o.line)).collect::<Vec<_>>()
        };
        let (common, clk) = (dts.join("common.dtsi"), dts.join("sub/clk.dtsi"));
        assert_eq!(seen("/pmic"), [(common, 3), ("/k/b.dts".into(), 4)]);
        assert_eq!(seen("/clk"), [(clk, 2)]);
    }

    /// An origin through a link, as in `scripts/dtc/include-prefixes`, names the real file.
    #[cfg(unix)]
    #[test]
    fn origins_through_links_name_the_real_file() {
        let root =
            std::env::temp_dir().join(format!("{}-link-{}", crate::NAME, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("real")).unwrap();
        fs::write(root.join("real/a.dtsi"), "").unwrap();
        std::os::unix::fs::symlink("real", root.join("inc")).unwrap();
        let doc = read(
            "/ { /* inc/a.dtsi:1:3-3:1 */\n\tx; /* inc/a.dtsi:2:2-2:4 */\n};\n",
            &root,
        );
        let real = dunce::canonicalize(root.join("real/a.dtsi")).unwrap();
        assert_eq!(doc.nodes[0].origin.as_ref().unwrap().file, real);
        assert_eq!(doc.nodes[0].props[0].origin.as_ref().unwrap().file, real);
        fs::remove_dir_all(&root).unwrap();
    }
}
