//! Zephyr build directory: discovery, overlay lookup, dtc check, stale hint.
//!
//! dtective reads what a Zephyr build left behind and never runs a build itself.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// What dtective needs to know about one Zephyr build.
#[derive(Debug, Clone)]
pub struct Build {
    pub dir: PathBuf,
    /// `<dir>/zephyr/zephyr.dts`, the merged devicetree.
    pub dts: PathBuf,
    pub zephyr_base: PathBuf,
    /// `APPLICATION_SOURCE_DIR`.
    pub app_dir: PathBuf,
    /// `APPLICATION_CONFIG_DIR`, where Zephyr looks for overlays; the app dir when absent.
    pub config_dir: PathBuf,
    /// Board target as given to the build, e.g. `stm32mp135f_dk` or `nrf5340dk/nrf5340/cpuapp`.
    pub board: String,
    /// Overlay files in the order Zephyr applies them.
    pub overlays: Vec<PathBuf>,
    /// The last `CONF_FILE`, such as the application's `prj.conf`: a line added there wins.
    pub conf_file: Option<PathBuf>,
    pub binding_dirs: Vec<PathBuf>,
    /// Nearest ancestor of `zephyr_base` holding `.west/`.
    pub west_root: Option<PathBuf>,
}

/// Find the build for `dir`: a build directory, or an application directory with a `build/` subdir;
/// for a sysbuild build, its default image.
pub fn discover(dir: &Path) -> Result<Build> {
    let is_build =
        |d: &Path| d.join("CMakeCache.txt").is_file() && d.join("zephyr/zephyr.dts").is_file();
    let image = |d: PathBuf| {
        let (default, all) = domains(&d)?;
        all.into_iter().find(|(n, _)| *n == default).map(|(_, p)| p)
    };
    let found = [dir.to_path_buf(), dir.join("build")]
        .into_iter()
        .flat_map(|d| [Some(d.clone()), image(d)])
        .flatten()
        .find(|d| is_build(d));
    let Some(dir) = found else {
        let shown = crate::slashed(dir);
        // A configure that stopped before the devicetree leaves the cache alone.
        if let Some(b) = [dir.to_path_buf(), dir.join("build")]
            .into_iter()
            .find(|d| d.join("CMakeCache.txt").is_file())
        {
            bail!(
                "{}: the build stopped before it wrote zephyr/zephyr.dts; fix its first error and \
                 build again",
                crate::slashed(&b)
            );
        }
        if dir.join("CMakeLists.txt").is_file() {
            bail!(
                "{shown}: this application is not built yet; build it, then run {} again:\n  \
                 west build -b BOARD {shown}",
                crate::NAME
            );
        }
        bail!("{shown}: no Zephyr build here or in build/ (CMakeCache.txt and zephyr/zephyr.dts)");
    };
    let cache_path = dir.join("CMakeCache.txt");
    let cache =
        parse_cache(&fs::read_to_string(&cache_path).with_context(|| crate::slashed(&cache_path))?);
    let get = |key: &str| cache.get(key).map(String::as_str).unwrap_or_default();
    let path = |key: &str| match get(key) {
        "" => bail!("{}: {key} missing", crate::slashed(&cache_path)),
        v => Ok(PathBuf::from(v)),
    };

    let zephyr_base = path("ZEPHYR_BASE")?;
    let app_dir = path("APPLICATION_SOURCE_DIR")?;
    let config_dir = path("APPLICATION_CONFIG_DIR").unwrap_or_else(|_| app_dir.clone());
    let board = get("CACHED_BOARD").to_string();
    // The files the build applied, from build_info.yml, else from the cache of a build without it.
    let info = Info::read(&dir);
    let files = |f: Option<&Files>, key: &str| match f {
        Some(f) => f.all(&app_dir),
        None => (list(get(key))
            .into_iter()
            .chain(list(get(&format!("EXTRA_{key}")))))
        .map(|f| app_dir.join(f))
        .collect(),
    };
    let overlays = files(
        info.as_ref().map(|i| &i.cmake.devicetree),
        "DTC_OVERLAY_FILE",
    );
    let conf_file = files(info.as_ref().map(|i| &i.cmake.kconfig), "CONF_FILE").pop();
    let mut binding_dirs: Vec<PathBuf> = list(get("CACHED_DTS_ROOT_BINDINGS"))
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let base_bindings = zephyr_base.join("dts/bindings");
    if !binding_dirs.contains(&base_bindings) {
        binding_dirs.push(base_bindings);
    }
    let west_root = zephyr_base
        .ancestors()
        .find(|d| d.join(".west").is_dir())
        .map(Path::to_path_buf);

    Ok(Build {
        dts: dir.join("zephyr/zephyr.dts"),
        dir,
        zephyr_base,
        app_dir,
        config_dir,
        board,
        overlays,
        conf_file,
        binding_dirs,
        west_root,
    })
}

/// The parts of `build_info.yml` dtective reads.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Info {
    pub cmake: Cmake,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Cmake {
    pub board: Board,
    pub devicetree: Files,
    pub kconfig: Files,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Board {
    pub name: String,
    pub path: Vec<PathBuf>,
    pub qualifiers: String,
    pub revision: String,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub(crate) struct Files {
    pub user_files: Vec<PathBuf>,
    pub extra_user_files: Vec<PathBuf>,
}

impl Info {
    pub(crate) fn read(dir: &Path) -> Option<Info> {
        let text = fs::read_to_string(dir.join("build_info.yml")).ok()?;
        serde_saphyr::from_str(&text).ok()
    }
}

impl Files {
    /// The files in the order the build applied them, as absolute paths.
    pub(crate) fn all(&self, app_dir: &Path) -> Vec<PathBuf> {
        let files = self.user_files.iter().chain(&self.extra_user_files);
        files.map(|f| app_dir.join(f)).collect()
    }
}

#[derive(serde::Deserialize)]
struct Domains {
    default: String,
    domains: Vec<Domain>,
}

#[derive(serde::Deserialize)]
struct Domain {
    name: String,
    build_dir: PathBuf,
}

/// The images of the sysbuild build in `dir` (its `domains.yaml`): the default image's name, and
/// every image's name and build directory.
pub fn domains(dir: &Path) -> Option<(String, Vec<(String, PathBuf)>)> {
    let text = fs::read_to_string(dir.join("domains.yaml")).ok()?;
    let d: Domains = serde_saphyr::from_str(&text).ok()?;
    let all = d.domains.into_iter().map(|d| (d.name, d.build_dir));
    Some((d.default, all.collect()))
}

/// `KEY:TYPE=VALUE` lines of a `CMakeCache.txt`, keyed by `KEY`.
fn parse_cache(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with("//"))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| {
            (
                k.split_once(':').map_or(k, |(k, _)| k).to_string(),
                v.to_string(),
            )
        })
        .collect()
}

/// A CMake list: `;` or space separated.
fn list(value: &str) -> Vec<&str> {
    value.split([';', ' ']).filter(|s| !s.is_empty()).collect()
}

/// Board file names from general to specific: `b`, `b_soc`, `b_soc_cpu` (revision dropped).
fn board_names(board: &str) -> Vec<String> {
    let parts: Vec<&str> = board.split('/').collect();
    let base = parts[0].split('@').next().unwrap_or_default();
    (1..=parts.len())
        .map(|n| [&[base], &parts[1..n]].concat().join("_"))
        .collect()
}

/// The overlay to put an override block in: the last overlay applied, or
/// `boards/<board>_<qualifiers>.overlay` to create when the build has none, the name Zephyr looks
/// for (a bare board name only when the target was given without qualifiers).
pub fn edit_overlay(build: &Build) -> PathBuf {
    build.overlays.last().cloned().unwrap_or_else(|| {
        let name = board_names(&build.board).pop().unwrap_or_default();
        build
            .config_dir
            .join("boards")
            .join(format!("{name}.overlay"))
    })
}

/// Whether `file` lies in the application's source or configuration directory, symlinks and `..`
/// resolved as far as the file exists, so a fix may be written to it.
pub fn in_app(build: &Build, file: &Path) -> bool {
    let real = |p: &Path| {
        p.ancestors()
            .find_map(|a| Some(dunce::canonicalize(a).ok()?.join(p.strip_prefix(a).ok()?)))
    };
    let Some(file) = real(file).filter(|f| !f.components().any(|c| c == Component::ParentDir))
    else {
        return false;
    };
    [&build.app_dir, &build.config_dir]
        .into_iter()
        .filter_map(|d| real(d))
        .any(|d| file.starts_with(d))
}

/// The warning flags Zephyr's `dts.cmake` runs dtc with.
pub const DTC_FLAGS: [&str; 4] = [
    "-E",
    "unit_address_vs_reg",
    "-Wno-unique_unit_address",
    "-Wunique_unit_address_if_enabled",
];

/// Run `dtc` on `text`, or on the file `blob` when the tree is one, with the warning `flags` and
/// return its stderr (warnings and errors); its output goes to stdout, which is dropped. A blob
/// is read as one because the text it prints has its phandles as numbers, which dtc's checks take
/// for cells that should be references. Fails only if dtc cannot run.
pub fn dtc_check(text: &str, blob: Option<&Path>, dtc: &Path, flags: &[String]) -> Result<String> {
    let format = if blob.is_some() { "dtb" } else { "dts" };
    let mut child = Command::new(dtc)
        .args(["-I", format, "-O", "dts", "-b", "0"])
        .args(flags)
        .arg(blob.unwrap_or(Path::new("-")))
        .stdin(if blob.is_some() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => anyhow::anyhow!("{} not found in PATH", dtc.display()),
            _ => anyhow::Error::new(e).context("running dtc"),
        })?;
    let input = text.to_string();
    // dtc may stop reading early on a syntax error, so a failed write is not an error.
    let writer = (child.stdin.take())
        .map(|mut stdin| std::thread::spawn(move || stdin.write_all(input.as_bytes())));
    let out = child.wait_with_output().context("running dtc")?;
    let _ = writer.map(|w| w.join());
    Ok(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// The sources the build's devicetree read, as `zephyr/zephyr.dts.d` lists them: its files and
/// the headers they include; empty without that file.
pub fn read(build: &Build) -> Vec<PathBuf> {
    let deps = fs::read_to_string(build.dir.join("zephyr/zephyr.dts.d"));
    deps.map_or_else(|_| Vec::new(), |d| depfile_sources(&d))
}

/// The sources [`read`] lists that are newer than `zephyr.dts`.
pub fn stale(build: &Build) -> Vec<PathBuf> {
    let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(built) = modified(&build.dts) else {
        return Vec::new();
    };
    let newer = |p: &PathBuf| modified(p).is_some_and(|t| t > built);
    read(build).into_iter().filter(newer).collect()
}

/// Prerequisites of a make depfile (`target: a \` newline `b`), read through the escapes the
/// preprocessor writes, as GCC's mkdeps does: before a space, 2N+1 backslashes are N backslashes
/// and the space, 2N are N backslashes ending the name; `\#` is `#`, the backslashes before it
/// kept as written; `$$` is `$`. Any other `\` is part of a Windows path.
fn depfile_sources(text: &str) -> Vec<PathBuf> {
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    let (mut out, mut word) = (Vec::new(), String::new());
    for (_, deps) in joined.lines().filter_map(|l| l.split_once(": ")) {
        let mut chars = deps.chars().chain([' ']).peekable();
        while let Some(c) = chars.next() {
            let mut slashes = usize::from(c == '\\');
            while c == '\\' && chars.next_if_eq(&'\\').is_some() {
                slashes += 1;
            }
            match (c, chars.peek()) {
                ('\\', Some(' ' | '\t')) => {
                    word.extend(std::iter::repeat_n('\\', slashes / 2));
                    if slashes % 2 == 1 {
                        word.extend(chars.next());
                    }
                }
                ('\\', Some('#')) => {
                    word.extend(std::iter::repeat_n('\\', slashes - 1));
                    word.extend(chars.next());
                }
                ('\\', _) => word.extend(std::iter::repeat_n('\\', slashes)),
                ('$', Some('$')) => word.extend(chars.next()),
                (c, _) if c.is_whitespace() => {
                    out.extend((!word.is_empty()).then(|| std::mem::take(&mut word).into()))
                }
                (c, _) => word.push(c),
            }
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// A fix goes only to a file under the application or its configuration directory.
    #[test]
    fn fixes_stay_in_the_application() {
        let ws =
            std::env::temp_dir().join(format!("{}-in-app-{}", crate::NAME, std::process::id()));
        let _ = fs::remove_dir_all(&ws);
        for d in ["app/boards", "conf", "common"] {
            fs::create_dir_all(ws.join(d)).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(ws.join("common"), ws.join("app/shared")).unwrap();
        let build = Build {
            dir: ws.join("build"),
            dts: ws.join("build/zephyr/zephyr.dts"),
            zephyr_base: ws.join("zephyr"),
            app_dir: ws.join("app"),
            config_dir: ws.join("conf"),
            board: "demo".into(),
            overlays: Vec::new(),
            conf_file: None,
            binding_dirs: Vec::new(),
            west_root: None,
        };
        let ok = |f: &str| in_app(&build, &ws.join(f));
        assert!(ok("app/boards/demo.overlay") && ok("app/new/x.overlay") && ok("conf/a.overlay"));
        assert!(!ok("app/../common/board.overlay") && !ok("common/board.overlay"));
        assert!(!ok("app/new/../../common/b.overlay"));
        #[cfg(unix)]
        assert!(!ok("app/shared/board.overlay"));
        assert!(!in_app(&build, Path::new("/etc/x.overlay")));
        fs::remove_dir_all(&ws).unwrap();
    }

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/build");

    /// A fresh scratch directory under the system temp dir.
    pub(crate) fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "{}-build-{}-{name}",
            crate::NAME,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn cache_keys() {
        let cache = parse_cache(&fs::read_to_string(format!("{FIXTURES}/CMakeCache.txt")).unwrap());
        assert_eq!(cache["ZEPHYR_BASE"], "/ws/zephyr");
        assert_eq!(cache["CACHED_BOARD"], "demo");
        assert_eq!(cache["DTC_OVERLAY_FILE"], "");
        assert_eq!(
            list(&cache["CACHED_DTS_ROOT_BINDINGS"]),
            ["/ws/zephyr/dts/bindings", "/ws/mod/dts/bindings"]
        );
        assert!(!cache.contains_key("// comment line"));
    }

    #[test]
    fn depfile() {
        let deps =
            depfile_sources(&fs::read_to_string(format!("{FIXTURES}/zephyr.dts.d")).unwrap());
        assert_eq!(
            deps,
            [
                PathBuf::from("/ws/zephyr/misc/empty_file.c"),
                "/ws/b/demo.dts".into(),
                "/ws/app/app.overlay".into()
            ]
        );
        let windows =
            "C:\\b\\zephyr.dts.pre: C:\\zp\\My\\ Board\\b.dts \\\r\n C:/zp/a$$\\#.dtsi\r\n";
        let deps = depfile_sources(windows);
        assert_eq!(
            deps,
            [r"C:\zp\My Board\b.dts", "C:/zp/a$#.dtsi"].map(PathBuf::from)
        );
        // GCC keeps the backslash before `#` and doubles the ones before a space.
        let windows =
            r"C:\b\zephyr.dts.pre: C:\ws\\#old\a.dts C:\ws\new\\\ x.dts C:\ws\dir\\ C:\c.dts";
        assert_eq!(
            depfile_sources(windows),
            [
                r"C:\ws\#old\a.dts",
                r"C:\ws\new\ x.dts",
                r"C:\ws\dir\",
                r"C:\c.dts"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn discover_app_dir_and_stale() {
        let app = scratch("app");
        let build = app.join("build");
        fs::create_dir_all(build.join("zephyr")).unwrap();
        let base = app.join("ws/zephyr");
        fs::create_dir_all(app.join("ws/.west")).unwrap();
        let fixture_app = Path::new(FIXTURES).join("app");
        fs::write(
            build.join("CMakeCache.txt"),
            format!(
                "ZEPHYR_BASE:PATH={}\nAPPLICATION_SOURCE_DIR:PATH={}\nCACHED_BOARD:STRING=other\nDTC_OVERLAY_FILE:STRING=\n",
                base.display(),
                fixture_app.display()
            ),
        )
        .unwrap();
        let src = app.join("board.dts");
        fs::write(&src, "/dts-v1/;\n/ { };\n").unwrap();
        fs::write(build.join("zephyr/zephyr.dts"), "/dts-v1/;\n/ { };\n").unwrap();
        fs::write(
            build.join("zephyr/zephyr.dts.d"),
            format!(
                "empty_file.o: {} \\\n {}\n",
                src.display(),
                base.join("gone.dtsi").display()
            ),
        )
        .unwrap();

        // Zephyr found no overlay, so the build applied none.
        let b = discover(&app).unwrap();
        assert_eq!(b.dir, build);
        assert_eq!(b.config_dir, fixture_app);
        assert!(b.overlays.is_empty());
        assert_eq!(b.binding_dirs, [base.join("dts/bindings")]);
        assert_eq!(b.west_root.as_deref(), Some(app.join("ws").as_path()));
        assert_eq!(edit_overlay(&b), fixture_app.join("boards/other.overlay"));
        // The EXTRA_ files apply last, from build_info.yml, else from the cache.
        fs::write(
            build.join("build_info.yml"),
            "cmake:\n  devicetree:\n    user-files:\n     - 'app.overlay'\n    extra-user-files:\n     \
             - 'fix.overlay'\n  kconfig:\n    user-files:\n     - 'prj.conf'\n    extra-user-files:\n     \
             - 'extra.conf'\n",
        )
        .unwrap();
        let b = discover(&app).unwrap();
        let fix = fixture_app.join("fix.overlay");
        assert_eq!(b.overlays, [fixture_app.join("app.overlay"), fix.clone()]);
        assert_eq!(edit_overlay(&b), fix);
        assert_eq!(b.conf_file, Some(fixture_app.join("extra.conf")));
        fs::remove_file(build.join("build_info.yml")).unwrap();
        let cache = fs::read_to_string(build.join("CMakeCache.txt")).unwrap();
        fs::write(
            build.join("CMakeCache.txt"),
            cache
                + "EXTRA_DTC_OVERLAY_FILE:UNINITIALIZED=fix.overlay\nCONF_FILE:STRING=prj.conf\n\
                     EXTRA_CONF_FILE:UNINITIALIZED=extra.conf\n",
        )
        .unwrap();
        let b = discover(&app).unwrap();
        assert_eq!(b.overlays, [fix]);
        assert_eq!(b.conf_file, Some(fixture_app.join("extra.conf")));
        assert!(stale(&b).is_empty());

        let later = SystemTime::now() + Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(stale(&b), [src]);

        let none = Build {
            overlays: Vec::new(),
            conf_file: None,
            board: "x/soc".into(),
            ..b
        };
        assert_eq!(
            edit_overlay(&none),
            fixture_app.join("boards/x_soc.overlay")
        );
        assert!(discover(&app.join("ws")).is_err());

        // A sysbuild top directory opens its default image.
        let sys = app.join("sys");
        fs::create_dir_all(&sys).unwrap();
        let domains_yaml = format!(
            "default: hello\nbuild_dir: {0}\ndomains:\n  - name: mcuboot\n    build_dir: {0}/mcuboot\n  \
             - name: hello\n    build_dir: {1}\nflash_order:\n  - mcuboot\n  - hello\n",
            sys.display(),
            build.display()
        );
        fs::write(sys.join("domains.yaml"), domains_yaml).unwrap();
        assert_eq!(discover(&sys).unwrap().dir, build);
        let (default, all) = domains(&sys).unwrap();
        assert_eq!((default.as_str(), all.len()), ("hello", 2));
        fs::remove_dir_all(&app).unwrap();
    }

    #[test]
    fn dtc() {
        if Command::new("dtc").arg("--version").output().is_err() {
            eprintln!("dtc missing, skipped");
            return;
        }
        let zephyr = DTC_FLAGS.map(String::from);
        let check = |text: &str| dtc_check(text, None, Path::new("dtc"), &zephyr).unwrap();
        assert_eq!(check("/dts-v1/;\n/ { a = <1>; };\n"), "");
        let broken = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/broken.dts"
        ))
        .unwrap();
        assert!(check(&broken).contains("rror"));
        // A blob is read as one, with the flags given.
        let blob =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/blob/conflict.dtb");
        let quiet = ["-Wno-simple_bus_reg".to_string()];
        let found = dtc_check("", Some(&blob), Path::new("dtc"), &quiet).unwrap();
        assert!(
            found.starts_with("<stdout>: Warning (unique_unit_address)"),
            "{found}"
        );
        assert_eq!(found.lines().count(), 1, "{found}");
    }

    #[test]
    fn real_zephyr_build() {
        let Some((_, dir)) = crate::build_in("zephyr/build") else {
            return;
        };
        let b = discover(&dir).unwrap();
        assert_eq!(b.board, "stm32mp135f_dk");
        assert!(b.dts.is_file());
        assert!(b.binding_dirs.contains(&b.zephyr_base.join("dts/bindings")));
        assert!(b.west_root.is_some());
        let _ = stale(&b);
    }
}
