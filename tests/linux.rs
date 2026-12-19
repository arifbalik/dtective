//! The command line on what is not a Zephyr build: a `.dtb`, a kernel build directory, and the
//! `tree` every `--json` report starts with, with `no_origins` for a kernel tree read from its
//! blob.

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

/// The commands for Zephyr builds stop with one line on a `.dtb` or a kernel build, while `pins`
/// reads a kernel tree; a kernel build alone says how to build its devicetrees; a source file's
/// reports name its tree `dts`.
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
    let on = |cmd: &str, what: &str| format!("{cmd} is Zephyr only; on {what} use node, find");
    for build in [out.clone(), format!("{out}/arch")] {
        fails(
            &["explain", "--build", &build, "-"],
            &on("explain", "a kernel build"),
            1,
        );
    }
    fails(&["--log", &dts, &dtb], &on("--log", "a blob"), 1);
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

    // A kernel tree without its preprocessed source is read from the blob: the text reports say
    // why in one line, the --json reports in no_origins.
    let st = PathBuf::from(&out).join("arch/arm/boot/dts/st");
    std::fs::create_dir_all(&st).unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/linux/blob/values.dtb"
    );
    std::fs::copy(fixture, st.join("b.dtb")).unwrap();
    let b = st.join("b.dtb").to_str().unwrap().to_string();
    // A path given from where the program runs lies in the kernel build too.
    let mut c = Command::new(env!("CARGO_BIN_EXE_dtective"));
    let o = c
        .args(["explain", "--build", "b.dtb", "-"])
        .current_dir(&st)
        .output();
    let err = String::from_utf8(o.unwrap().stderr).unwrap();
    assert!(err.contains(&on("explain", "a kernel build")), "{err}");
    let o = run(&["board", "--build", &b]);
    let err = String::from_utf8(o.stderr).unwrap();
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains(".b.dtb.dts.tmp is missing; the tree is read from the blob"));
    let o = run(&["board", "--json", "--build", &b]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(o.stderr.is_empty() && json["tree"] == "linux", "{json}");
    let why = json["no_origins"].as_str().unwrap();
    assert!(why.ends_with(".b.dtb.dts.tmp is missing"), "{why}");
    let o = run(&["pins", "--json", "--build", &b]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(o.status.success() && json.is_array(), "{json}");
    let o = run(&["diff", "--json", &b, &b]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(
        o.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        json["no_origins"][0]
            .as_str()
            .unwrap()
            .ends_with("is missing")
    );

    // A blob alone gets the checks that need no sources, through the phandles it holds itself;
    // register overlaps and writes with no effect need sources to tell .dtsi pairs apart.
    let f = PathBuf::from(&dtb).with_file_name("faults.dtb");
    std::fs::copy(fixture.replace("values", "faults"), &f).unwrap();
    let o = run(&["problems", "--json", "--build", f.to_str().unwrap()]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let checked = json["checked"].as_array().unwrap();
    assert!(!checked.contains(&"register overlaps".into()), "{json}");
    assert!(!checked.contains(&"writes with no effect".into()), "{json}");
    let rows = json["rows"].as_array().unwrap();
    let want = "okay i2c@40012000 references disabled dma@48000000 (dmas)";
    let row = rows.iter().find(|r| r["message"] == want).expect(want);
    assert!(
        row["fix"]
            .as_str()
            .unwrap()
            .ends_with("or remove dmas from i2c@40012000"),
        "{row}"
    );

    // dtc's problems on a blob name no line in it, nor Zephyr.
    if Command::new("dtc").arg("--version").output().is_ok() {
        let c = PathBuf::from(&dtb).with_file_name("c.dtb");
        std::fs::copy(fixture.replace("values", "conflict"), &c).unwrap();
        let o = run(&["problems", "--json", "--build", c.to_str().unwrap()]);
        let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let row = &json["rows"][0];
        assert_eq!(
            (&row["line"], &row["place"]),
            (&0.into(), &c.to_str().unwrap().replace('\\', "/").into())
        );
        assert!(
            row["fix"]
                .as_str()
                .unwrap()
                .ends_with("in the source of the tree")
        );
    }
    std::fs::remove_dir_all(PathBuf::from(dts).parent().unwrap()).unwrap();
}

/// On the MP135F-DK kernel tree `pins` lists the pins and says how the kernel settles a conflict,
/// `problems` says so in its why, and the text `board` has no Pins part, as on Zephyr.
#[test]
fn kernel_pins() {
    let Some(build) = dtective::kernel::linux_build() else {
        return;
    };
    let dtb = build.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
    let dtb = dtb.to_str().unwrap();
    let out = |args: &[&str]| String::from_utf8(run(args).stdout).unwrap();
    let pins = out(&["pins", "--build", dtb]);
    let settled = "Conflicts: two enabled nodes request the same pin, the second request fails\n";
    assert!(pins.contains(settled), "{pins}");
    let json: serde_json::Value =
        serde_json::from_str(&out(&["pins", "--json", "--build", dtb])).unwrap();
    assert!(json.as_array().unwrap().len() > 50, "{json}");
    let problems = out(&["problems", "--build", dtb]);
    assert!(
        problems.contains("the second request for it fails, -EBUSY for a GPIO."),
        "{problems}"
    );
    let board = out(&["board", "--build", dtb]);
    assert!(!board.contains("Pins"), "{board}");
}
