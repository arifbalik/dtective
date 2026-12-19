//! The live tree of a running Linux system: its flattened devicetree, the device the kernel made
//! for each node and the driver bound to it, what waits in deferred probe, and the kernel config.
//!
//! One walk prints all of it as text with the blob last. Over ssh it is the POSIX sh script
//! [`SCRIPT`]; on the board itself it is [`walk`], which prints the same bytes; [`parse`] reads
//! both into a [`Snapshot`].

use anyhow::{Context, Result, bail};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::SystemTime;

/// The walk sent to `sh -s` over ssh. Its first argument is the root the system is mounted at.
pub const SCRIPT: &str = include_str!("live.sh");

/// Where the live tree is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// The system dtective runs on.
    Local,
    /// A host reached with the system `ssh`, as `ssh:host` names it.
    Ssh(&'a str),
}

impl<'a> Target<'a> {
    /// `ssh:host` as a target; `None` for anything else.
    pub fn parse(arg: &'a str) -> Option<Self> {
        let host = arg.strip_prefix("ssh:")?;
        (!host.is_empty()).then_some(Target::Ssh(host))
    }
}

/// One device whose `of_node` points into the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The devicetree path of its node, such as `/soc/i2c@40012000`.
    pub node: String,
    /// The device name, such as `40012000.i2c`.
    pub name: String,
    /// The bound driver, `None` when no driver holds the device.
    pub driver: Option<String>,
}

/// A device waiting in deferred probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deferred {
    pub name: String,
    /// The reason the kernel gives; kernels before 5.9 and some drivers give none.
    pub reason: Option<String>,
}

/// The live tree as read at one moment; a new read makes a new snapshot.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// When the walk started.
    pub read_at: SystemTime,
    /// The bytes of `/sys/firmware/fdt`.
    pub fdt: Vec<u8>,
    /// Every device with an `of_node`, sorted by node.
    pub devices: Vec<Device>,
    /// The deferred probe list; `None` when debugfs could not be read.
    pub deferred: Option<Vec<Deferred>>,
    /// `/proc/config.gz` as text; `None` when the kernel does not provide it.
    pub config: Option<String>,
}

/// What the kernel made of one node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State<'a> {
    /// A device of the node is bound to these drivers.
    Bound(Vec<&'a str>),
    /// The node has a device, no driver holds it and it is not waiting.
    NoDriver,
    /// The kernel created no device for the node.
    NoDevice,
    /// A device of the node waits in deferred probe, with the kernel's reason when it gives one.
    Deferred(Option<&'a str>),
    /// The node has a device that no driver holds, and debugfs could not be read to tell
    /// whether it waits in deferred probe.
    DeferredUnknown,
}

impl Snapshot {
    /// The state of the node at devicetree path `node`.
    pub fn state(&self, node: &str) -> State<'_> {
        let devices: Vec<&Device> = self.devices.iter().filter(|d| d.node == node).collect();
        if devices.is_empty() {
            return State::NoDevice;
        }
        let mut drivers: Vec<&str> = Vec::new();
        for driver in devices.iter().filter_map(|d| d.driver.as_deref()) {
            if !drivers.contains(&driver) {
                drivers.push(driver);
            }
        }
        if !drivers.is_empty() {
            return State::Bound(drivers);
        }
        let Some(deferred) = &self.deferred else {
            return State::DeferredUnknown;
        };
        let waiting = devices
            .iter()
            .find_map(|d| deferred.iter().find(|w| w.name == d.name));
        waiting.map_or(State::NoDriver, |w| State::Deferred(w.reason.as_deref()))
    }
}

/// Reads the live tree of `target` and stamps it with the time the read started.
pub fn read(target: Target) -> Result<Snapshot> {
    let at = SystemTime::now();
    let out = match target {
        Target::Local => walk(Path::new("/")),
        Target::Ssh(host) => ssh("ssh", host)?,
    };
    parse(&out, at)
}

/// Runs [`SCRIPT`] on `host` with `program` (the system `ssh`), the host after `--` so it is
/// never read as an option, and returns what it printed.
fn ssh(program: &str, host: &str) -> Result<Vec<u8>> {
    let mut child = Command::new(program)
        .args(["--", host, "sh", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    // A connection that fails closes the pipe early; its error is on stderr.
    let _ = child.stdin.take().unwrap().write_all(SCRIPT.as_bytes());
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("no message");
        bail!("ssh {host}: {}", line.trim());
    }
    Ok(out.stdout)
}

/// The walk of [`SCRIPT`] in Rust, over the system mounted at `root`: the same bytes.
pub fn walk(root: &Path) -> Vec<u8> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let link = |p: &Path| {
        fs::read_link(p)
            .ok()
            .map(|t| t.to_string_lossy().into_owned())
    };
    let mut devices: Vec<String> = walkdir::WalkDir::new(root.join("sys/devices"))
        .into_iter()
        .flatten()
        .filter(|e| e.file_name() == "of_node")
        .filter_map(|e| {
            let dir = e.path().parent()?;
            let target = link(e.path())?;
            let node = target
                .split_once("/firmware/devicetree/base")
                .map_or(&*target, |(_, p)| p);
            let node = if node.is_empty() { "/" } else { node };
            let driver = link(&dir.join("driver")).and_then(|t| name(Path::new(&t)));
            Some(format!(
                "{node}\t{}\t{}\n",
                name(dir)?,
                driver.unwrap_or_default()
            ))
        })
        .collect();
    devices.sort();
    let mut out = format!("@devices\n{}", devices.concat()).into_bytes();
    let mut section = |head: &str, text: Option<Vec<u8>>, otherwise: &str| match text {
        // As sh's $(...) leaves it: trailing newlines dropped, one added back.
        Some(t) => {
            let end = t.iter().rposition(|&b| b != b'\n').map_or(0, |i| i + 1);
            out.extend_from_slice(format!("{head}\n").as_bytes());
            out.extend_from_slice(&t[..end]);
            out.push(b'\n');
        }
        None => out.extend_from_slice(format!("{otherwise}\n").as_bytes()),
    };
    let deferred = fs::read(root.join("sys/kernel/debug/devices_deferred")).ok();
    section("@deferred", deferred, "@deferred unreadable");
    section(
        "@config",
        gunzip(&root.join("proc/config.gz")),
        "@config absent",
    );
    match fs::read(root.join("sys/firmware/fdt")) {
        Ok(fdt) => out.extend([b"@fdt\n".as_slice(), &fdt].concat()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => out.extend(b"@fdt absent\n"),
        Err(_) => out.extend(b"@fdt denied\n"),
    }
    out
}

/// `file` decompressed by the system's `gzip -dc`, else `zcat`, as the script does it.
fn gunzip(file: &Path) -> Option<Vec<u8>> {
    [("gzip", &["-dc"][..]), ("zcat", &[])]
        .into_iter()
        .find_map(|(program, args)| {
            let input = fs::File::open(file).ok()?;
            let out = Command::new(program)
                .args(args)
                .stdin(input)
                .stderr(Stdio::null())
                .output();
            out.ok().filter(|o| o.status.success()).map(|o| o.stdout)
        })
}

/// Reads what [`SCRIPT`] or [`walk`] printed, read at `read_at`. Lines before the walk's start,
/// such as a login script's greeting, are skipped.
pub fn parse(out: &[u8], read_at: SystemTime) -> Result<Snapshot> {
    let find = |hay: &[u8], pat: &[u8]| hay.windows(pat.len()).position(|w| w == pat);
    let start = find(out, b"@devices\n").context("the target did not run dtective's walk")?;
    let out = &out[start..];
    let (text, fdt) = match find(out, b"\n@fdt\n") {
        Some(i) => (&out[..=i], Some(&out[i + 6..])),
        None => (out, None),
    };
    let mut snap = Snapshot {
        read_at,
        fdt: Vec::new(),
        devices: Vec::new(),
        deferred: None,
        config: None,
    };
    let mut section = "";
    for line in String::from_utf8_lossy(text).lines() {
        if let Some(head) = line.strip_prefix('@') {
            match head {
                "deferred" => snap.deferred = Some(Vec::new()),
                "config" => snap.config = Some(String::new()),
                "fdt denied" => bail!(
                    "/sys/firmware/fdt can only be read by root: connect as root (ssh:root@host) or run \
                     dtective as root"
                ),
                "fdt absent" => bail!(
                    "the target has no /sys/firmware/fdt: its kernel did not boot from a devicetree"
                ),
                _ => {}
            }
            section = head;
            continue;
        }
        let mut fields = line.splitn(3, '\t').map(str::to_owned);
        let given = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        match (section, &mut snap.deferred, &mut snap.config) {
            ("devices", ..) => snap.devices.push(Device {
                node: fields.next().unwrap_or_default(),
                name: fields.next().unwrap_or_default(),
                driver: given(fields.next()),
            }),
            ("deferred", Some(list), _) if !line.is_empty() => list.push(Deferred {
                name: fields.next().unwrap_or_default(),
                reason: given(fields.next()).map(|r| r.trim().to_owned()),
            }),
            ("config", _, Some(config)) => {
                config.push_str(line);
                config.push('\n');
            }
            _ => {}
        }
    }
    snap.fdt = fdt
        .filter(|f| !f.is_empty())
        .context("the walk printed no devicetree")?
        .to_vec();
    Ok(snap)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    const FDT: &[u8] = b"\xd0\x0d\xfe\xed\n@fdt\n\x00\xff";

    /// A fake system root: sysfs with devices, drivers and nodes, debugfs, /proc/config.gz and
    /// the blob.
    fn fake(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "{}-live-{name}-{}",
            crate::NAME,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let base = "firmware/devicetree/base";
        // (device directory under sys/devices, node, driver)
        let devices = [
            ("platform/root", "", ""),
            (
                "platform/soc/40012000.i2c",
                "/soc/i2c@40012000",
                "stm32f7-i2c",
            ),
            // Two devices on one node: the adapter has no driver of its own.
            ("platform/soc/40012000.i2c/i2c-0", "/soc/i2c@40012000", ""),
            ("platform/soc/44000000.spi", "/soc/spi@44000000", ""),
            ("platform/soc/50000000.usb", "/soc/usb@50000000", ""),
            ("platform/soc/my bus/a dev", "/soc/my node", "my drv"),
            // The second device on the node waits, the first does not.
            ("platform/soc/0.spi-cs", "/soc/spi@44000000", ""),
            // Three drivers on one node, one twice. A capital sorts first in C and between the
            // lower-case names in en_US, so a sort that follows the locale shows.
            ("platform/soc/1000.serial", "/soc/Serial@1000", "uart"),
            (
                "platform/soc/1000.serial/1000.serial:0",
                "/soc/Serial@1000",
                "ctrl",
            ),
            (
                "platform/soc/1000.serial/1000.serial:0/1000.serial:0.0",
                "/soc/Serial@1000",
                "port",
            ),
            (
                "platform/soc/1000.serial/1000.serial:1",
                "/soc/Serial@1000",
                "ctrl",
            ),
        ];
        for (dir, node, driver) in devices {
            let dir = root.join("sys/devices").join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::create_dir_all(root.join(format!("sys/{base}{node}"))).unwrap();
            let up = "../".repeat(
                dir.strip_prefix(root.join("sys"))
                    .unwrap()
                    .components()
                    .count(),
            );
            symlink(format!("{up}{base}{node}"), dir.join("of_node")).unwrap();
            if !driver.is_empty() {
                fs::create_dir_all(root.join("sys/bus/platform/drivers").join(driver)).unwrap();
                symlink(
                    format!("{up}bus/platform/drivers/{driver}"),
                    dir.join("driver"),
                )
                .unwrap();
            }
        }
        // A device without of_node and one whose of_node is not a link are left out.
        fs::create_dir_all(root.join("sys/devices/virtual/misc/nodt")).unwrap();
        fs::write(root.join("sys/devices/virtual/misc/nodt/of_node"), "").unwrap();
        fs::create_dir_all(root.join("sys/kernel/debug")).unwrap();
        fs::write(
            root.join("sys/kernel/debug/devices_deferred"),
            "44000000.spi\tspi: wait for dma\n",
        )
        .unwrap();
        fs::write(root.join("sys/firmware/fdt"), FDT).unwrap();
        fs::create_dir_all(root.join("proc")).unwrap();
        let gz = Command::new("sh")
            .args([
                "-c",
                "printf 'CONFIG_I2C_STM32F7=y\\n\\n# CONFIG_FOO is not set\\n' | gzip -c",
            ])
            .output()
            .unwrap();
        fs::write(root.join("proc/config.gz"), gz.stdout).unwrap();
        root
    }

    /// What `shell` (such as `["busybox", "sh"]`) prints running the script over `root`, in a
    /// locale that does not sort bytewise.
    fn run_sh(shell: &[&str], root: &Path) -> Vec<u8> {
        let mut child = Command::new(shell[0])
            .env("LC_ALL", "en_US.UTF-8")
            .args(&shell[1..])
            .arg("-s")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(SCRIPT.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap().stdout
    }

    fn shells() -> Vec<&'static [&'static str]> {
        let mut shells: Vec<&[&str]> = vec![&["sh"]];
        if Command::new("busybox")
            .arg("true")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            shells.push(&["busybox", "sh"]);
        }
        shells
    }

    /// The sh script and the Rust walk print the same bytes, and the parser reads the four states.
    #[test]
    fn script_and_walk_agree() {
        let root = fake("agree");
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        let snap = parse(&out, at).unwrap();
        assert_eq!(snap.read_at, at);
        assert_eq!(snap.fdt, FDT);
        assert_eq!(snap.devices.len(), 11, "{:?}", snap.devices);
        assert_eq!(
            snap.config.as_deref(),
            Some("CONFIG_I2C_STM32F7=y\n\n# CONFIG_FOO is not set\n")
        );
        assert_eq!(snap.state("/"), State::NoDriver);
        assert_eq!(
            snap.state("/soc/i2c@40012000"),
            State::Bound(vec!["stm32f7-i2c"])
        );
        assert_eq!(snap.state("/soc/my node"), State::Bound(vec!["my drv"]));
        assert_eq!(
            snap.state("/soc/Serial@1000"),
            State::Bound(vec!["uart", "ctrl", "port"])
        );
        assert_eq!(
            snap.state("/soc/spi@44000000"),
            State::Deferred(Some("spi: wait for dma"))
        );
        assert_eq!(snap.state("/soc/usb@50000000"), State::NoDriver);
        assert_eq!(snap.state("/soc/timer"), State::NoDevice);

        // Without debugfs or config.gz, and with a blob only root may read.
        fs::remove_file(root.join("sys/kernel/debug/devices_deferred")).unwrap();
        fs::remove_file(root.join("proc/config.gz")).unwrap();
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        let snap = parse(&out, at).unwrap();
        assert_eq!(snap.state("/soc/spi@44000000"), State::DeferredUnknown);
        assert_eq!(snap.state("/soc/usb@50000000"), State::DeferredUnknown);
        assert_eq!(
            snap.state("/soc/i2c@40012000"),
            State::Bound(vec!["stm32f7-i2c"])
        );
        assert_eq!(snap.config, None);
        let fdt = root.join("sys/firmware/fdt");
        fs::set_permissions(&fdt, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads the file whatever its mode; the check only holds for other users.
        if fs::read(&fdt).is_err() {
            let out = walk(&root);
            for shell in shells() {
                assert_eq!(run_sh(shell, &root), out, "{shell:?}");
            }
            let err = parse(&out, at).unwrap_err().to_string();
            assert!(err.contains("root"), "{err}");
        }
        fs::remove_file(&fdt).unwrap();
        let out = walk(&root);
        for shell in shells() {
            assert_eq!(run_sh(shell, &root), out, "{shell:?}");
        }
        assert!(
            parse(&out, at)
                .unwrap_err()
                .to_string()
                .contains("no /sys/firmware/fdt")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// Over a stand-in `ssh` that checks its arguments: a host starting with `-` stays after `--`.
    #[test]
    fn ssh_host_after_dashes() {
        let root = fake("ssh");
        let host = "-oProxyCommand=touch pwned";
        let fake_ssh = root.join("ssh");
        fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\n[ \"$1\" = -- ] && [ \"$2\" = '{host}' ] && [ \"$3 $4\" = 'sh -s' ] && [ $# = 4 ] \
                 || {{ echo \"bad arguments: $*\" >&2; exit 255; }}\nexec sh -s '{}'\n",
                root.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let ssh_path = fake_ssh.to_str().unwrap();
        assert_eq!(ssh(ssh_path, host).unwrap(), walk(&root));
        let err = ssh(ssh_path, "other").unwrap_err().to_string();
        assert_eq!(err, "ssh other: bad arguments: -- other sh -s");
        assert_eq!(Target::parse("ssh:-x"), Some(Target::Ssh("-x")));
        assert_eq!(Target::parse("ssh:"), None);
        assert_eq!(Target::parse("board.dtb"), None);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A login greeting before the walk, a kernel without deferred reasons, and output that is
    /// not the walk.
    #[test]
    fn parse_edges() {
        let at = SystemTime::UNIX_EPOCH;
        let out = b"Welcome\n@devices\n/a\ta.dev\t\n@deferred\na.dev\n\n@config absent\n@fdt\n\xd0";
        let snap = parse(out, at).unwrap();
        assert_eq!(snap.state("/a"), State::Deferred(None));
        assert_eq!(snap.fdt, b"\xd0");
        assert!(parse(b"sh: not found\n", at).is_err());
        assert!(parse(b"@devices\n@fdt\n", at).is_err());
    }

    /// Both walks over this machine's own /sys and /proc print the same bytes.
    #[test]
    fn this_host() {
        assert_eq!(run_sh(&["sh"], Path::new("")), walk(Path::new("/")));
    }
}
