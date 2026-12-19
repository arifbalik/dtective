//! The command line on what is not a Zephyr build: a `.dtb`, a kernel build directory, and the
//! `tree` every `--json` report starts with.

use std::path::PathBuf;
use std::process::{Command, Output};

const NAME: &str = env!("CARGO_PKG_NAME");

/// The program with `args`, reading no config file.
fn run(args: &[&str]) -> Output {
    let config = std::env::temp_dir().join(format!("{NAME}-linux-test-no-config"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_dtective"));
    c.args(args).env("DTECTIVE_CONFIG_DIR", config);
    c.output().unwrap()
}

/// A kernel build directory with no devicetree built, one `.dtb` alone and one source file.
fn scratch() -> (PathBuf, PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("{NAME}-linux-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    // Resolved, as the program names it: the temp folder may be a link, as on macOS.
    let dir = dunce::canonicalize(dir).unwrap();
    let config = "#\n# Linux/arm 6.12.0 Kernel Configuration\n#\n";
    std::fs::write(dir.join("out/.config"), config).unwrap();
    std::fs::write(dir.join("a.dtb"), dtective::kernel::MAGIC).unwrap();
    std::fs::write(dir.join("bad.dtb"), "/dts-v1/;\n").unwrap();
    std::fs::write(dir.join("a.dts"), "/dts-v1/;\n/ { n { }; };\n").unwrap();
    (dir.join("out"), dir.join("a.dtb"), dir.join("a.dts"))
}

/// The commands for Zephyr builds stop with one line on a `.dtb` or a kernel build; a kernel
/// build alone says how to build its devicetrees; a source file's reports name its tree `dts`.
#[test]
fn not_zephyr() {
    let (out, dtb, dts) = scratch();
    let [out, dtb, dts] = [&out, &dtb, &dts].map(|p| p.to_str().unwrap().to_string());
    let fails = |args: &[&str], want: &str, lines: usize| {
        let o = run(args);
        let err = String::from_utf8(o.stderr).unwrap();
        assert_eq!(o.status.code(), Some(2), "{args:?}: {err}");
        assert!(o.stdout.is_empty() && err.lines().count() == lines, "{err}");
        assert!(err.contains(want), "{args:?}: {err}");
    };
    fails(&["pins", "--build", &dtb], "pins is for Zephyr builds", 1);
    for build in [out.clone(), format!("{out}/arch")] {
        fails(
            &["explain", "--build", &build, "-"],
            "explain is for Zephyr builds",
            1,
        );
    }
    fails(&["--log", &dts, &dtb], "--log is for Zephyr builds", 1);
    let shown = out.replace('\\', "/");
    fails(
        &["board", "--build", &out],
        &format!("make -C {shown} ARCH=arm dtbs"),
        2,
    );
    let bad = dtb.replace("a.dtb", "bad.dtb");
    fails(
        &["board", "--build", &bad],
        "bad.dtb: not a devicetree blob",
        1,
    );
    let o = run(&["node", "--all", "--json", "--build", &dts]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let trees: Vec<_> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|n| &n["tree"])
        .collect();
    assert_eq!(trees, ["dts", "dts"], "{json}");
    let o = run(&["diff", "--json", &dts, &dts]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(json["tree"], serde_json::json!(["dts", "dts"]));
    std::fs::remove_dir_all(PathBuf::from(dts).parent().unwrap()).unwrap();
}
