//! The command line on a live tree read over ssh, through a stand-in `ssh` first on PATH that
//! runs the walk over a fake system root.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NAME: &str = env!("CARGO_PKG_NAME");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/linux/live");

/// The system at `root` with the board fixture's blob `dtb`: the uart bound, the touch
/// controller deferred, the crc with a device and no driver; the blob only root may read when
/// `denied`.
fn system(root: &Path, dtb: &str, denied: bool) {
    devices(
        root,
        &[
            ("1000.serial", "/soc/serial@1000", "acme-uart"),
            ("2000.i2c", "/soc/i2c@2000", "acme-i2c"),
            ("2000.i2c/i2c-0/0-005d", "/soc/i2c@2000/touch@5d", ""),
            ("3000.crc", "/soc/crc@3000", ""),
        ],
    );
    fs::create_dir_all(root.join("sys/kernel/debug")).unwrap();
    let deferred = "0-005d\tacme-touch: waiting for regulator\n";
    fs::write(root.join("sys/kernel/debug/devices_deferred"), deferred).unwrap();
    let fdt = root.join("sys/firmware/fdt");
    fs::copy(Path::new(FIXTURES).join(dtb), &fdt).unwrap();
    if denied {
        fs::set_permissions(&fdt, fs::Permissions::from_mode(0o000)).unwrap();
    }
}

/// Devices under `root`'s platform bus, each a directory, a node and a driver or none.
fn devices(root: &Path, devices: &[(&str, &str, &str)]) {
    let base = "firmware/devicetree/base";
    for &(dir, node, driver) in devices {
        let dir = root.join("sys/devices/platform/soc").join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(root.join(format!("sys/{base}{node}"))).unwrap();
        let up = "../".repeat(dir.strip_prefix(root.join("sys")).unwrap().iter().count());
        symlink(format!("{up}{base}{node}"), dir.join("of_node")).unwrap();
        if !driver.is_empty() {
            fs::create_dir_all(root.join("sys/bus/platform/drivers").join(driver)).unwrap();
            let to = format!("{up}bus/platform/drivers/{driver}");
            symlink(to, dir.join("driver")).unwrap();
        }
    }
}

/// The pins fixture's system: the pin controller with its GPIO banks, the uart bound and the
/// camera without a driver, and debugfs saying what holds the pins.
fn pins(root: &Path) {
    system(root, "pins.dtb", false);
    let ctl = "soc:pinctrl@50002000";
    devices(
        root,
        &[
            (ctl, "/soc/pinctrl@50002000", "stm32mp135-pinctrl"),
            (
                "soc:pinctrl@50002000/gpiochip0",
                "/soc/pinctrl@50002000/gpio@50002000",
                "",
            ),
            ("40010000.serial", "/soc/serial@40010000", "stm32-usart"),
            ("5a000000.dcmipp", "/soc/dcmipp@5a000000", ""),
        ],
    );
    let dir = root.join("sys/kernel/debug/pinctrl").join(ctl);
    fs::create_dir_all(&dir).unwrap();
    let mux = "pin 9 (PA9): UNCLAIMED\npin 13 (PA13): GPIO GPIOA:525\npin 48 (PD0): UNCLAIMED\n\
               pin 54 (PD6): device 40010000.serial function af8 group PD6\n";
    fs::write(dir.join("pinmux-pins"), mux).unwrap();
    let gpio = "gpiochip0: 16 GPIOs, parent: platform/soc:pinctrl@50002000, GPIOA:\n \
                gpio-13  (PA13                |red:status          ) out hi ACTIVE LOW\n";
    fs::write(root.join("sys/kernel/debug/gpio"), gpio).unwrap();
}

/// The module files of the board's kernel: the uart's driver built in, the touch controller's a
/// module that is loaded, nothing for the crc.
fn modules(root: &Path) {
    let lib = root.join("lib/modules/6.1.0");
    fs::create_dir_all(&lib).unwrap();
    fs::create_dir_all(root.join("proc/sys/kernel")).unwrap();
    fs::write(root.join("proc/sys/kernel/osrelease"), "6.1.0\n").unwrap();
    let alias = "alias of:N*T*Cacme,touch acme_touch\nalias of:N*T*Cacme,touchC* acme_touch\n";
    fs::write(lib.join("modules.alias"), alias).unwrap();
    let builtin =
        "acme_uart.file=drivers/tty/serial/acme-uart\0acme_uart.alias=of:N*T*Cacme,uart\0";
    fs::write(lib.join("modules.builtin.modinfo"), builtin).unwrap();
    fs::write(
        root.join("proc/modules"),
        "acme_touch 16384 0 - Live 0xbf000000\n",
    )
    .unwrap();
}

/// A scratch folder with a stand-in `ssh` in `bin`: it takes `-- HOST sh -s` only, and runs the
/// walk over `user` for a host with a user other than root, `booted` for host `booted`, else
/// `board`; `name` keeps each test's folder apart.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{NAME}-live-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    system(&dir.join("board"), "board.dtb", false);
    modules(&dir.join("board"));
    system(&dir.join("booted"), "booted.dtb", false);
    system(&dir.join("user"), "board.dtb", true);
    pins(&dir.join("pins"));
    fs::create_dir_all(dir.join("bin")).unwrap();
    let ssh = dir.join("bin/ssh");
    let script = format!(
        "#!/bin/sh\n[ \"$1 $3 $4 $#\" = '-- sh -s 4' ] || {{ echo \"bad arguments: $*\" >&2; exit 255; }}\n\
         case $2 in root@*|board) r=board ;; booted) r=booted ;; pins) r=pins ;; *@*) r=user ;; esac\n\
         exec sh -s '{}'/$r\n",
        dir.display()
    );
    fs::write(&ssh, script).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// The program with `args`, the stand-in ssh of `dir` first on PATH.
fn run(dir: &Path, args: &[&str]) -> Output {
    let path = std::env::var("PATH").unwrap_or_default();
    Command::new(env!("CARGO_BIN_EXE_dtective"))
        .args(args)
        .env("PATH", format!("{}:{path}", dir.join("bin").display()))
        .env("DTECTIVE_CONFIG_DIR", dir.join("no-config"))
        .output()
        .unwrap()
}

/// A node's report says what the kernel made of it; a user that is not root gets one line and
/// exit 1; diff against the board names what the bootloader changed; pins say what the kernel
/// holds them with.
#[test]
fn live_tree_over_ssh() {
    let dir = scratch("ssh");
    let touch = "/soc/i2c@2000/touch@5d";
    let o = run(&dir, &["node", touch, "--build", "ssh:board", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let want = serde_json::json!([{"state": "deferred", "device": "0-005d",
        "reason": "acme-touch: waiting for regulator"}]);
    assert_eq!(json["context"]["driver"], want, "{json}");
    let want = serde_json::json!([{"state": "loaded", "name": "acme_touch"}]);
    assert_eq!(json["context"]["modules"], want, "{json}");
    assert_eq!(
        json["kconfig"]["note"]["text"],
        "which symbol builds this node needs --build <dtb>"
    );
    let o = run(&dir, &["node", "/soc/serial@1000", "--build", "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains(
            "\ndriver\n  ● acme-uart bound to 1000.serial\n    built in, drivers/tty/serial/acme-uart\n"
        ),
        "{text}"
    );
    // The board's module files name the driver of a node that has none.
    let o = run(&dir, &["node", "/soc/crc@3000", "--build", "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    let want = "  ○ no driver bound to 3000.crc\n    no module on board matches acme,crc\n";
    assert!(text.contains(want), "{text}");

    let user = dir.join("user/sys/firmware/fdt");
    // Root reads the blob whatever its mode; the check only holds for other users.
    if fs::read(user).is_err() {
        let o = run(&dir, &["board", "--build", "ssh:arif@board"]);
        let err = String::from_utf8(o.stderr).unwrap();
        let want = "ssh:arif@board: /sys/firmware/fdt is readable by root only; use ssh:root@board";
        assert_eq!(err, format!("{NAME}: {want}\n"));
        assert_eq!(o.status.code(), Some(1));
    }

    let board = Path::new(FIXTURES).join("board.dtb");
    let o = run(&dir, &["diff", board.to_str().unwrap(), "ssh:booted"]);
    let text = String::from_utf8(o.stdout).unwrap();
    let want = "~ /chosen\n    + bootargs = \"console=ttyS0\"\n~ /memory@80000000\n    \
                ~ reg = <0x80000000 0x20000000> → <0x80000000 0x1e000000>\n\
                ~ /soc/crc@3000  okay → disabled\n3 nodes changed\n";
    assert_eq!((text.as_str(), o.status.code()), (want, Some(1)));
    // The other side of such a diff is a dtb.
    let dts = Path::new(FIXTURES).join("board.dts");
    let o = run(&dir, &["diff", dts.to_str().unwrap(), "ssh:booted"]);
    let err = String::from_utf8(o.stderr).unwrap();
    assert!(err.contains("diff with a live tree takes a .dtb"), "{err}");

    let o = run(&dir, &["pins", "ssh:pins"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.starts_with("4 pins used · 1 conflict · 2 differ from the kernel\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "  ○ dcmipp@5a000000  2 pins UNCLAIMED  PA9 PD0  no driver bound to 5a000000.dcmipp\n"
        ),
        "{text}"
    );
    assert!(text.contains("\n  PA13 ✗ led-red · button-user                                  red:status out hi ACTIVE LOW\n"), "{text}");
    assert_eq!(o.status.code(), Some(0));
    fs::remove_dir_all(&dir).unwrap();
}

/// pins, board, problems, node and find take a live tree with `--build` beside it, the dtb of
/// its kernel build, in either order, as the explorer does.
#[test]
fn live_tree_beside_its_build() {
    let dir = scratch("build");
    let dtb = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/linux/used-by/build/arch/arm/boot/dts/acme.dtb"
    );
    // With a kernel build, a device no driver holds has none, where without one only no driver
    // is bound to it, and the reports are of a kernel tree.
    let o = run(&dir, &["pins", "ssh:pins", "--build", dtb]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("  5a000000.dcmipp has no driver\n"), "{text}");
    for args in [
        &["board", "--build", dtb, "ssh:board", "--json"][..],
        &["problems", "ssh:board", "--build", dtb, "--json"],
    ] {
        let o = run(&dir, args);
        let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(json["tree"], "linux", "{args:?}");
    }
    // dt-validate checks the build's blob alone, never a live tree or a blob outside a build.
    let blob = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/linux/blob/values.dtb"
    );
    for (args, checks) in [
        (&["problems", "--build", dtb, "--json"][..], true),
        (&["problems", "ssh:board", "--build", dtb, "--json"], false),
        (&["problems", "--build", blob, "--json"], false),
    ] {
        let o = run(&dir, args);
        let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        let checked = json["checked"].to_string();
        let schema = checked.contains("dt-validate") || checked.contains("processed-schema");
        assert_eq!(schema, checks, "{args:?}: {checked}");
    }
    let o = run(
        &dir,
        &["node", "/soc/serial@1000", "ssh:board", "--build", dtb],
    );
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("\ndriver\n  ● acme-uart bound to 1000.serial\nimplemented by\n"),
        "{text}"
    );
    let o = run(&dir, &["find", "crc", "--build", dtb, "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.contains("/soc/crc@3000"), "{text}");
    fs::remove_dir_all(&dir).unwrap();
}

/// diff between a kernel build's dtb and a live tree whose phandles are numbered otherwise:
/// `dma-masters`, which no rule types, compares by the nodes the live numbers point at, both
/// ways round, so equal numbers that point elsewhere are a change and renumbered ones are not.
/// Runs dtc, which gives the kernel tree its references; skipped without it.
#[test]
fn diff_compares_live_numbers_by_node() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("live-diff-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let dts = dir.join("build/arch/arm/boot/dts");
    fs::create_dir_all(&dts).unwrap();
    let config =
        "#\n# Automatically generated file; DO NOT EDIT.\n# Linux/arm 7.3.9 Kernel Configuration\n";
    fs::write(dir.join("build/.config"), config).unwrap();
    let head = "/dts-v1/;\n/ {\n#address-cells = <1>;\n#size-cells = <1>;\n";
    let kernel = format!(
        "{head}dma1: dma@1000 {{ reg = <0x1000 0x100>; }};\n\
         dma2: dma@2000 {{ reg = <0x2000 0x100>; }};\n\
         router@3000 {{ reg = <0x3000 0x100>; dma-masters = <&dma1 &dma2>; }};\n\
         router@4000 {{ reg = <0x4000 0x100>; dma-masters = <&dma1 &dma2>; }};\n}};\n"
    );
    let live = format!(
        "{head}dma@1000 {{ reg = <0x1000 0x100>; phandle = <2>; }};\n\
         dma@2000 {{ reg = <0x2000 0x100>; phandle = <1>; }};\n\
         router@3000 {{ reg = <0x3000 0x100>; dma-masters = <2 1>; }};\n\
         router@4000 {{ reg = <0x4000 0x100>; dma-masters = <1 2>; }};\n}};\n"
    );
    let tmp = dts.join(".board.dtb.dts.tmp");
    fs::write(&tmp, kernel).unwrap();
    fs::write(dir.join("live.dts"), live).unwrap();
    let dtc = |from: &Path, to: &Path| {
        Command::new("dtc")
            .args(["-q", "-I", "dts", "-O", "dtb", "-o"])
            .args([to, from])
            .status()
    };
    let dtb = dts.join("board.dtb");
    if dtc(&tmp, &dtb).is_err() {
        fs::remove_dir_all(&dir).unwrap();
        return eprintln!("no dtc");
    }
    assert!(
        dtc(&dir.join("live.dts"), &dir.join("live.dtb"))
            .unwrap()
            .success()
    );
    system(
        &dir.join("live"),
        dir.join("live.dtb").to_str().unwrap(),
        false,
    );
    fs::create_dir_all(dir.join("bin")).unwrap();
    let ssh = format!("#!/bin/sh\nexec sh -s '{}/live'\n", dir.display());
    fs::write(dir.join("bin/ssh"), ssh).unwrap();
    fs::set_permissions(dir.join("bin/ssh"), fs::Permissions::from_mode(0o755)).unwrap();
    let dtb = dtb.to_str().unwrap();
    for (args, want) in [
        ([dtb, "ssh:live"], "<&dma1 &dma2> → <0x01 0x02>"),
        (["ssh:live", dtb], "<0x01 0x02> → <&dma1 &dma2>"),
    ] {
        let o = run(&dir, &["diff", "--color", "never", args[0], args[1]]);
        let text = String::from_utf8(o.stdout).unwrap();
        let want = format!("~ /router@4000\n    ~ dma-masters = {want}\n1 node changed\n");
        assert_eq!(
            text,
            want,
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    // A live tree with --build shows the build's file history, labelled as coming from --build.
    let o = run(&dir, &["node", "/router@3000", "ssh:live", "--build", dtb]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("from --build") && text.contains("dma-masters"),
        "{text}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// explain on a live tree reads its kernel log over the same ssh, the walk apart, and ties a
/// device to its node by the name the walk gives it.
#[test]
fn explain_reads_the_live_kernel_log() {
    let dir = scratch("dmesg");
    let log = "[    9.512071] platform 0-005d: deferred probe pending: acme-touch: waiting for regulator\n\
               [    9.600000] random: crng init done\n";
    let dmesg = dir.join("bin/dmesg");
    fs::write(&dmesg, format!("#!/bin/sh\nprintf '%s' '{log}'\n")).unwrap();
    fs::set_permissions(&dmesg, fs::Permissions::from_mode(0o755)).unwrap();
    let o = run(&dir, &["explain", "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let want = "dmesg:1  [    9.512071] platform 0-005d: deferred probe pending: acme-touch: waiting for regulator\n\n\
                Decoded\n  0-005d  not probed by the end of boot: acme-touch: waiting for regulator\n\
                \x20 node      /soc/i2c@2000/touch@5d\n\n1 kernel log line explained\n";
    assert_eq!(text, want);
    fs::remove_dir_all(&dir).unwrap();
}
