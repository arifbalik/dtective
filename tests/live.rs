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
    let base = "firmware/devicetree/base";
    let devices = [
        ("1000.serial", "/soc/serial@1000", "acme-uart"),
        ("2000.i2c", "/soc/i2c@2000", "acme-i2c"),
        ("2000.i2c/i2c-0/0-005d", "/soc/i2c@2000/touch@5d", ""),
        ("3000.crc", "/soc/crc@3000", ""),
    ];
    for (dir, node, driver) in devices {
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
    fs::create_dir_all(root.join("sys/kernel/debug")).unwrap();
    let deferred = "0-005d\tacme-touch: waiting for regulator\n";
    fs::write(root.join("sys/kernel/debug/devices_deferred"), deferred).unwrap();
    let fdt = root.join("sys/firmware/fdt");
    fs::copy(Path::new(FIXTURES).join(dtb), &fdt).unwrap();
    if denied {
        fs::set_permissions(&fdt, fs::Permissions::from_mode(0o000)).unwrap();
    }
}

/// A scratch folder with a stand-in `ssh` in `bin`: it takes `-- HOST sh -s` only, and runs the
/// walk over `user` for a host with a user other than root, `booted` for host `booted`, else
/// `board`.
fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("{NAME}-live-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    system(&dir.join("board"), "board.dtb", false);
    system(&dir.join("booted"), "booted.dtb", false);
    system(&dir.join("user"), "board.dtb", true);
    fs::create_dir_all(dir.join("bin")).unwrap();
    let ssh = dir.join("bin/ssh");
    let script = format!(
        "#!/bin/sh\n[ \"$1 $3 $4 $#\" = '-- sh -s 4' ] || {{ echo \"bad arguments: $*\" >&2; exit 255; }}\n\
         case $2 in root@*|board) r=board ;; booted) r=booted ;; *@*) r=user ;; esac\n\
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
/// exit 1; diff against the board names what the bootloader changed; pins are the tree's.
#[test]
fn live_tree_over_ssh() {
    let dir = scratch();
    let touch = "/soc/i2c@2000/touch@5d";
    let o = run(&dir, &["node", touch, "--build", "ssh:board", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let want = serde_json::json!([{"state": "deferred", "device": "0-005d",
        "reason": "acme-touch: waiting for regulator"}]);
    assert_eq!(json["context"]["driver"], want, "{json}");
    assert_eq!(
        json["kconfig"]["note"]["text"],
        "which symbol builds this node needs --build <dtb>"
    );
    let o = run(&dir, &["node", "/soc/serial@1000", "--build", "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("\ndriver\n  ● acme-uart bound to 1000.serial\n"),
        "{text}"
    );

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

    // The pins are the tree's until the kernel's pin map is read.
    let o = run(&dir, &["pins", "--build", "ssh:board"]);
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("\nlive pins not read yet: tree only\n"),
        "{text}"
    );
    assert_eq!(o.status.code(), Some(0));
    fs::remove_dir_all(&dir).unwrap();
}
