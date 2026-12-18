//! The command line: help, usage errors and the exit status of problems and find.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::OnceLock;

const NAME: &str = env!("CARGO_PKG_NAME");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

/// The program with `args`, reading no config file.
fn run(args: &[&str]) -> Output {
    let config = std::env::temp_dir().join(format!("{NAME}-cli-test-no-config"));
    let mut c = Command::new(env!("CARGO_BIN_EXE_dtective"));
    c.args(args).env("DTECTIVE_CONFIG_DIR", config);
    c.output().unwrap()
}

/// The program with `args` and the workspace's Zephyr tree in its config, so a file opened on
/// its own is checked against Zephyr's bindings; `None`, with a note, without that tree.
fn run_with_zephyr(args: &[&str]) -> Option<Output> {
    let ws = dtective::workspace().filter(|w| w.join("zephyr/dts/bindings").is_dir());
    let Some(ws) = ws else {
        eprintln!("skipped: no Zephyr tree in the workspace");
        return None;
    };
    let config = std::env::temp_dir().join(format!("{NAME}-cli-test-zephyr"));
    std::fs::create_dir_all(&config).unwrap();
    let toml = format!(
        "[zephyr]\nbase = {:?}\nworkspace = {ws:?}\n",
        ws.join("zephyr")
    );
    std::fs::write(config.join("config.toml"), toml).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_dtective"));
    Some(
        c.args(args)
            .env("DTECTIVE_CONFIG_DIR", config)
            .output()
            .unwrap(),
    )
}

/// The fault fixture copied out of the checkout, so that no `.west` above it gives the program a
/// workspace with Zephyr's bindings.
fn faults() -> &'static str {
    static COPY: OnceLock<PathBuf> = OnceLock::new();
    let copy = COPY.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("{NAME}-cli-test-faults"));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("faults.dts");
        std::fs::copy(format!("{FIXTURES}/faults.dts"), &copy).unwrap();
        dunce::canonicalize(copy).unwrap()
    });
    copy.to_str().unwrap()
}

fn text(b: Vec<u8>) -> String {
    String::from_utf8(b).unwrap()
}

/// `-V` and `--version` print the name and version alone, after a command too, and exit with 0.
#[test]
fn version() {
    let want = format!("{NAME} {}\n", env!("CARGO_PKG_VERSION"));
    for args in [&["-V"][..], &["--version"], &["problems", "--version"]] {
        let out = run(args);
        assert!(out.status.success(), "{args:?}");
        assert_eq!(text(out.stdout), want, "{args:?}");
    }
}

/// `-h`, `--help` and `help` print the help to stdout, coloured only on a terminal; a usage error
/// prints the error, then the same help, to stderr and exits with 2. Any other error exits with 2 too,
/// without the help.
#[test]
fn help_and_usage_errors() {
    let full = text(run(&["--help"]).stdout);
    let help = &full;
    let first = format!(
        "{{{{●}}}} dtective {}\n\nusage: ",
        env!("CARGO_PKG_VERSION")
    );
    assert!(help.starts_with(&first) && !help.contains('\x1b'), "{help}");
    for word in [
        "node",
        "problems",
        "pins",
        "board",
        "diff",
        "explain",
        "--json",
        "--prop",
        "--log",
        "--at",
        "--format",
        "--color",
        "ssh:HOST",
        "/sys/firmware/fdt",
        "[--build DTB]",
    ] {
        assert!(help.contains(word), "{word} missing in\n{help}");
    }
    for args in [&["-h"][..], &["help"], &["node", "-h"]] {
        let o = run(args);
        assert!(o.status.success(), "{args:?}");
        assert_eq!(text(o.stdout), full);
    }
    let faults = faults();
    for (args, error) in [
        (&["--bogus"][..], "unknown option --bogus"),
        (&["node"], "node needs a node label or path"),
        (&["pins", "--prop", "x"], "pins takes no --prop"),
        (&["diff", "build"], "diff needs two builds"),
        (&["find", " "], "find needs a text"),
        (
            &["problems", "build"],
            "problems takes no path: use --build DIR",
        ),
        (&["node", "--all", "x"], "node --all takes no node"),
        (&["problems", "--format", "xml"], "unknown format xml"),
        (&["problems", "--format", "github", "--json"], "not both"),
        (
            &["pins", "--format", "svg", "--json"],
            "pins takes --json or --format, not both",
        ),
        (
            &["pins", "--format", "github"],
            "pins takes no --format github",
        ),
        (&["lsp", "--format", "html"], "lsp takes no --format"),
        (&["board", "--build"], "--build needs a value"),
        (&["--at", "a.dts"], "--at takes FILE:LINE, not a.dts"),
        (&["pins", "--at", "a.dts:1"], "pins takes no --at"),
        (
            &["pins", "--color", "yes"],
            "--color takes auto, always or never, not yes",
        ),
        (&["--color", "always"], " takes no --color"),
    ] {
        let o = run(args);
        let err = text(o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}");
        assert!(err.starts_with(&format!("{NAME}: ")), "{err}");
        assert!(err.contains(error) && err.ends_with(help), "{err}");
    }
    for (args, error) in [
        (&["/no/such/dir"][..], "/no/such/dir"),
        (&["node", "nosuch", "--build", faults], "no node nosuch"),
        (&["problems", "--build", "/no/such/dir"], "/no/such/dir"),
        (&["diff", faults, "/no/such/dir"], "/no/such/dir"),
    ] {
        let o = run(args);
        let err = text(o.stderr);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(o.stdout.is_empty(), "{args:?}");
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(
            err.starts_with(&format!("{NAME}: ")) && err.contains(error),
            "{err}"
        );
    }
}

/// An application with no build, or a build that stopped before the devicetree, says what to do,
/// in one error without the help.
#[test]
fn not_built() {
    let dir = std::env::temp_dir().join(format!("{NAME}-cli-test-not-built"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app/build")).unwrap();
    std::fs::write(dir.join("app/CMakeLists.txt"), "").unwrap();
    // The program names the application by its resolved path (macOS: /var is a link).
    let app = dunce::canonicalize(dir.join("app")).unwrap();
    let shown = app.to_str().unwrap().replace('\\', "/");
    let o = run(&[app.to_str().unwrap()]);
    let err = text(o.stderr);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(
        err,
        format!(
            "{NAME}: {shown}: this application is not built yet; build it, then run {NAME} \
             again:\n  west build -b BOARD {shown}\n"
        )
    );
    std::fs::write(app.join("build/CMakeCache.txt"), "").unwrap();
    let err = text(run(&["problems", "--build", app.to_str().unwrap()]).stderr);
    assert!(
        err.contains("/build: the build stopped before it wrote zephyr/zephyr.dts"),
        "{err}"
    );
    let err = text(run(&["problems", "--build", dir.to_str().unwrap()]).stderr);
    assert!(err.contains(": no Zephyr build here or in build/"), "{err}");
}

/// `--color always` colours the text in a pipe too, for `less -R`, and `--color never` gives
/// the plain text.
#[test]
fn colour_into_a_pipe() {
    let pins = |color: &str| {
        let o = run_with_zephyr(&["pins", "--color", color, "--build", faults()])?;
        Some(text(o.stdout))
    };
    let (Some(always), Some(never), Some(auto)) = (pins("always"), pins("never"), pins("auto"))
    else {
        return;
    };
    assert!(always.contains("\x1b["), "{always}");
    assert!(!never.contains('\x1b') && never == auto, "{never}");
}

/// `problems` fails when a problem is an error, for CI; its JSON holds that error.
#[test]
fn problems_exit_status() {
    let o = run(&["problems", "--json", "--build", faults()]);
    assert_eq!(o.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = json["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["severity"] == "error"), "{json}");
}

/// The commands read only the config's `[zephyr]` table: a bad colour or a stale layout key,
/// which only the explorer reads, fails none of them.
#[test]
fn commands_ignore_the_explorer_config() {
    let config = std::env::temp_dir().join(format!("{NAME}-cli-test-explorer-config"));
    std::fs::create_dir_all(&config).unwrap();
    let toml = "[layout]\nstale = 1\n[colors]\nnode = \"nocolour\"\n[zephyr]\n";
    std::fs::write(config.join("config.toml"), toml).unwrap();
    let faults = faults();
    for (args, code) in [
        (&["problems", "--build", faults][..], 1),
        (&["node", "uart4", "--build", faults], 0),
        (&["pins", "--build", faults], 0),
        (&["board", "--build", faults], 0),
        (&["diff", faults, faults], 0),
    ] {
        let o = Command::new(env!("CARGO_BIN_EXE_dtective"))
            .args(args)
            .env("DTECTIVE_CONFIG_DIR", &config)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(code), "{args:?}: {}", text(o.stderr));
    }
}

/// `problems --format github` prints one annotation per problem, the path relative to the
/// checkout, and fails on an error as the text does.
#[test]
fn problems_for_github() {
    let Some(o) = run_with_zephyr(&[
        "problems",
        "--format",
        "github",
        "--build",
        "tests/fixtures/faults.dts",
    ]) else {
        return;
    };
    assert_eq!(o.status.code(), Some(1));
    let out = text(o.stdout);
    let first = format!("::error file=tests/fixtures/faults.dts,line=38,title={NAME} binding::");
    assert!(
        out.starts_with(&(first + r#"parity "bogus" not in enum%0Aset parity"#)),
        "{out}"
    );
    assert!(out.lines().all(|l| l.starts_with("::")), "{out}");
    assert!(out.contains("::warning file="), "{out}");
}

/// `--format html` and `svg` print the coloured text as a page and a picture, in a pipe too,
/// without links.
#[test]
fn html_and_svg() {
    let faults = faults();
    for args in [
        &["node", "uart4", "--build", faults][..],
        &["node", "--all", "--build", faults],
        &["problems", "--build", faults],
        &["pins", "--build", faults],
        &["board", "--build", faults],
        &["find", "uart", "--build", faults],
        &["diff", faults, faults],
    ] {
        let o = |format| run(&[args, &["--format", format]].concat());
        let (html, svg) = (text(o("html").stdout), text(o("svg").stdout));
        assert!(html.starts_with("<!DOCTYPE html>"), "{args:?}: {html}");
        assert!(html.ends_with("</pre></body></html>\n"), "{args:?}: {html}");
        assert!(
            svg.starts_with("<svg ") && svg.ends_with("</svg>\n"),
            "{args:?}: {svg}"
        );
        if args[0] != "diff" {
            assert!(
                html.contains("<span style=") && svg.contains(" fill=\"#"),
                "{args:?}"
            );
        }
        assert!(!html.contains('\x1b') && !svg.contains('\x1b'), "{args:?}");
        assert!(!html.contains("<a ") && !svg.contains("<a "), "{args:?}");
        if args[0] == "node" {
            assert!(html.contains("uart4") && svg.contains("uart4"), "{args:?}");
        }
    }
    let log = format!("{FIXTURES}/logs/f-bad-type.log");
    let o = run(&[
        "explain",
        "--format",
        "svg",
        "--build",
        "/no/such/dir",
        &log,
    ]);
    assert!(text(o.stdout).contains("serial@40010000"));
}

/// A comment with a link and control characters in the excerpt of a problem: the page and the
/// picture keep its text and leave out the link and the characters XML does not allow.
#[test]
fn html_and_svg_of_hostile_text() {
    let dir = std::env::temp_dir().join(format!("{NAME}-cli-test-hostile"));
    std::fs::create_dir_all(&dir).unwrap();
    let dts = dir.join("faults.dts");
    let comment =
        "/* \x1b]8;;javascript:alert(1)\x1b\\click\x1b]8;;\x1b\\ \x07\x0c\x1b[2J\x1b(B in";
    let fixture = std::fs::read_to_string(format!("{FIXTURES}/faults.dts")).unwrap();
    let fixture = fixture.replacen("&uart5;    /* in", &format!("&uart5;    {comment}"), 1);
    std::fs::write(&dts, fixture).unwrap();
    for format in ["html", "svg"] {
        let o = run(&[
            "problems",
            "--format",
            format,
            "--build",
            dts.to_str().unwrap(),
        ]);
        let out = text(o.stdout);
        assert!(out.contains("click"), "{out}");
        assert!(!out.contains("<a ") && !out.contains("javascript"), "{out}");
        assert!(
            !out.contains(|c: char| c.is_control() && c != '\n'),
            "{out:?}"
        );
    }
}

/// On a terminal the text is coloured and links each `file:line` of a file that exists to the
/// file with OSC 8; `NO_COLOR` keeps the links and drops the colours. JSON and a pipe carry
/// neither. `script` gives the program a terminal, in its util-linux form.
#[test]
#[cfg(target_os = "linux")]
fn colours_and_links_on_a_terminal() {
    let bin = env!("CARGO_BIN_EXE_dtective");
    let on_tty = |args: &str, no_color: &str| {
        let cmd = format!("{bin} {args} --build '{}'", faults());
        let config = std::env::temp_dir().join(format!("{NAME}-cli-test-no-config"));
        let o = Command::new("script")
            .args(["-qec", &cmd, "/dev/null"])
            .env("DTECTIVE_CONFIG_DIR", config)
            .env("NO_COLOR", no_color)
            .output();
        o.ok().map(|o| text(o.stdout))
    };
    let Some(out) = on_tty("node uart4", "") else {
        return eprintln!("skipped: no script(1)");
    };
    let link = format!("\x1b]8;;file://{}\x1b\\", faults());
    let links = |s: &str| s.matches(&link).count();
    assert!(out.contains("\x1b[") && links(&out) > 0, "{out:?}");
    let plain = on_tty("node uart4", "1").unwrap();
    assert!(
        !plain.contains("\x1b[") && links(&plain) == links(&out),
        "{plain:?}"
    );
    for cmd in ["problems", "pins", "board"] {
        assert!(on_tty(cmd, "").unwrap().contains("\x1b["), "{cmd}");
        assert!(!on_tty(cmd, "1").unwrap().contains("\x1b["), "{cmd}");
    }
    assert!(!on_tty("node uart4 --json", "").unwrap().contains('\x1b'));
    assert!(
        !on_tty("problems --format github", "")
            .unwrap()
            .contains('\x1b')
    );
    assert!(!text(run(&["node", "uart4", "--build", faults()]).stdout).contains('\x1b'));
}

/// `find` prints each node it finds with why, its words joined; finding nothing exits with 1.
#[test]
fn find_nodes() {
    // The GIC is known by its binding, else by its compatible.
    let o = run(&["find", "irq", "53", "--build", faults()]);
    let with_zephyr = run_with_zephyr(&["find", "irq", "53", "--build", faults()]);
    for o in [Some(o), with_zephyr].into_iter().flatten() {
        assert!(o.status.success());
        assert_eq!(text(o.stdout), "uart4  /soc/serial@40010000  SPI 53\n");
    }
    let o = run(&["find", "0x4001", "--json", "--build", faults()]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let found: Vec<[&str; 3]> = (json.as_array().unwrap().iter())
        .map(|f| ["who", "by", "reason"].map(|k| f[k].as_str().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ["uart4", "reg", "reg 0x40010000"],
            ["uart5", "reg", "reg 0x40011000"],
            ["i2c1", "reg", "reg 0x40012000"]
        ]
    );
    let o = run(&["find", "uart4", "--json", "--build", faults()]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(json[0]["by"], "name");
    assert!(json[0]["reason"].is_null());
    let o = run(&["find", "0x40010004", "--build", faults()]);
    let out = text(o.stdout);
    assert_eq!(
        out,
        "uart4  /soc/serial@40010000  reg 0x40010000 holds 0x40010004\n"
    );
    let o = run(&["find", "nothing-here", "--build", faults()]);
    assert_eq!((o.status.code(), text(o.stdout)), (Some(1), String::new()));
    let o = run(&["find", "nothing-here", "--json", "--build", faults()]);
    assert_eq!((o.status.code(), text(o.stdout)), (Some(1), "[]\n".into()));
}

/// `node --all` gives the report of every node, the root first, as one JSON array.
#[test]
fn node_all() {
    let o = run(&["node", "--all", "--json", "--build", faults()]);
    assert!(o.status.success());
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let paths: Vec<&str> = (json.as_array().unwrap().iter())
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths.len(), 16);
    assert_eq!(paths[..2], ["/", "/chosen"]);
}

/// `diff` names the nodes whose status or values differ and the problems that come and go,
/// and fails when the builds differ.
#[test]
fn diff_two_builds() {
    let a = faults();
    let dir = std::env::temp_dir().join(format!("{NAME}-cli-test-diff"));
    std::fs::create_dir_all(&dir).unwrap();
    let b = dir.join("faults.dts");
    let dts = std::fs::read_to_string(a).unwrap();
    let dts = dts.replace(r#"parity = "bogus""#, r#"parity = "none""#);
    let dts = dts.replacen(r#"status = "disabled""#, r#"status = "okay""#, 1);
    std::fs::write(&b, dts).unwrap();
    let same = run(&["diff", a, a]);
    assert_eq!(same.status.code(), Some(0));
    assert_eq!(text(same.stdout), "no differences\n");
    let Some(o) = run_with_zephyr(&["diff", a, b.to_str().unwrap(), "--json"]) else {
        return;
    };
    assert_eq!(o.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let nodes = json["nodes"].as_array().unwrap();
    let node = |path: &str| nodes.iter().find(|n| n["path"] == path).unwrap();
    let parity = &node("/soc/serial@40010000")["props"][0];
    assert_eq!(
        (&parity["name"], &parity["new"]),
        (&"parity".into(), &r#""none""#.into())
    );
    let uart5 = node("/soc/serial@40011000");
    assert_eq!(
        (&uart5["old"], &uart5["new"]),
        (&"disabled".into(), &"okay".into())
    );
    let gone = json["problems_removed"].as_array().unwrap();
    assert!(
        gone.iter()
            .any(|r| r["message"].as_str().unwrap().contains("bogus")),
        "{json}"
    );
}

/// `explain` into a reader that has gone away ends quietly, like the other commands.
#[test]
fn explain_into_a_closed_pipe() {
    use std::io::Write;
    use std::process::Stdio;
    let log = std::fs::read(format!("{FIXTURES}/logs/f-bad-type.log")).unwrap();
    let config = std::env::temp_dir().join(format!("{NAME}-cli-test-no-config"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_dtective"))
        .arg("explain")
        .env("DTECTIVE_CONFIG_DIR", config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child.stdin.take().unwrap().write_all(&log).unwrap();
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", text(o.stderr));
}

/// `explain` without a log ends at once on an empty stdin or a socket nobody writes to, as an
/// agent's shell leaves open, and says what it waits for; a file or a socket that sends a log is read.
#[cfg(unix)]
#[test]
fn explain_without_a_log() {
    use std::io::Write;
    use std::process::Stdio;
    let config = std::env::temp_dir().join(format!("{NAME}-cli-test-no-config"));
    let explain = |stdin: Stdio| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_dtective"));
        c.args(["explain", "--build", "/no/such/dir", "--json"]);
        c.env("DTECTIVE_CONFIG_DIR", &config).stdin(stdin);
        c.output().unwrap()
    };
    let (socket, _open) = std::os::unix::net::UnixStream::pair().unwrap();
    let empty = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("empty.log");
    std::fs::write(&empty, "").unwrap();
    let file = std::fs::File::open(&empty).unwrap();
    for stdin in [
        Stdio::null(),
        Stdio::from(std::os::fd::OwnedFd::from(socket)),
        file.into(),
    ] {
        let o = explain(stdin);
        assert_eq!(o.status.code(), Some(2));
        let err = text(o.stderr);
        assert!(err.contains("explain waits for a build log"), "{err}");
    }
    let log = format!("{FIXTURES}/logs/f-bad-type.log");
    let o = explain(std::fs::File::open(&log).unwrap().into());
    assert!(o.status.success(), "{}", text(o.stderr));
    assert!(text(o.stdout).contains("serial@40010000"));
    // A socket that carries a log, as Node hands a child its stdin.
    let (socket, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
    writer.write_all(&std::fs::read(&log).unwrap()).unwrap();
    writer.shutdown(std::net::Shutdown::Write).unwrap();
    let o = explain(Stdio::from(std::os::fd::OwnedFd::from(socket)));
    assert!(o.status.success(), "{}", text(o.stderr));
    assert!(text(o.stdout).contains("serial@40010000"));
}

/// `explain --json` gives the decoded errors of the log.
#[test]
fn explain_as_json() {
    let log = format!("{FIXTURES}/logs/f-bad-type.log");
    let o = run(&["explain", "--json", "--build", "/no/such/dir", &log]);
    assert!(o.status.success(), "{}", text(o.stderr));
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let e = &json["errors"][0];
    assert_eq!(e["node"], "/soc/serial@40010000", "{json}");
    assert_eq!(e["checks"][0]["ok"], false, "{json}");
}

/// `wrap` passes a command's output and exit status on unchanged, and explains a devicetree error
/// below the output only when the command failed.
#[cfg(unix)]
#[test]
fn wrap_a_compiler() {
    let o = run(&["wrap", "--", "sh", "-c", "echo out; echo err >&2; exit 3"]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(
        (text(o.stdout), text(o.stderr)),
        ("out\n".into(), "err\n".into())
    );

    let passed = "echo \"warning: DT_N_S_soc unused\" >&2";
    let o = run(&["wrap", "--build", "/no/such/dir", "--", "sh", "-c", passed]);
    assert!(o.status.success());
    assert_eq!(text(o.stderr), "warning: DT_N_S_soc unused\n");

    let log = format!("{FIXTURES}/logs/a-console-off.log");
    let failed = format!("cat {log} >&2; exit 1");
    let o = run(&["wrap", "--build", "/no/such/dir", "--", "sh", "-c", &failed]);
    assert_eq!(o.status.code(), Some(1));
    let err = text(o.stderr);
    assert!(
        err.starts_with(&std::fs::read_to_string(&log).unwrap()),
        "{err}"
    );
    // Coloured into a pipe too, as ninja takes the colour out itself; NO_COLOR turns it off.
    assert!(err.contains("\x1b["), "{err}");
    let o = Command::new(env!("CARGO_BIN_EXE_dtective"))
        .args(["wrap", "--build", "/no/such/dir", "--", "sh", "-c", &failed])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let err = text(o.stderr);
    let head = format!("{{●}} {NAME} on the error above");
    assert!(err.contains(&head), "{err}");
    assert!(!err[err.find(&head).unwrap()..].contains('\x1b'), "{err}");

    let o = run(&["wrap", "sh"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(o.stderr));
    let o = run(&["wrap", "--"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(o.stderr));
    let o = run(&["wrap", "--", "/no/such/compiler"]);
    assert_eq!(o.status.code(), Some(127), "{}", text(o.stderr));
}
