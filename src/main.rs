mod lsp;
mod tui;

use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

use anyhow::{Context, bail};
use dtective::NAME;
use dtective::check::Severity;
use dtective::project::Project;
use dtective::report;
use tui::export::Format;
use tui::text::Ink;

/// The one help text: every command and option.
fn help() -> String {
    format!(
        "{{{{●}}}} {NAME} {}\n\nusage: {NAME} [--log LOG] [--at FILE:LINE] [BUILD-DIR | APP-DIR | DEVICETREE-FILE | DTB]
       {NAME} [--log LOG] [--dtb DTB] ssh:HOST|/sys/firmware/fdt
       {NAME} node LABEL|PATH|--all [--prop NAME] [--log LOG] [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format html|svg]
       {NAME} problems [--log LOG] [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format github|html|svg]
       {NAME} pins [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format html|svg]
       {NAME} board [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format html|svg]
       {NAME} find TEXT [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format html|svg]
       {NAME} diff BUILD-A BUILD-B [--json | --format html|svg]
       {NAME} explain [--build DIR | [--dtb DTB] ssh:HOST] [--json | --format html|svg] [LOG | -]
       {NAME} lsp
       {NAME} help

commands:
  (none)         open the explorer on a Zephyr build, an application with a build/ directory, a
                 .dtb in a Linux kernel build, a .dtb alone or a devicetree file, or on the live
                 tree of a running Linux system: /sys/firmware/fdt here, ssh:HOST over ssh
  node           a node's files, binding, Kconfig symbols, uses, problems and macros
  problems       every problem the checks find, on a .dtb those that need no Zephyr build; exits
                 with 1 when one is an error
  pins           the pins the nodes claim, conflicts marked
  board          the memory map, the buses with their devices, the roles /chosen gives
  find           the nodes whose name, label or compatible holds TEXT, that claim pin TEXT,
                 whose registers hold address TEXT (0x...), that sit on bus TEXT or take
                 interrupt TEXT (irq N); exits with 1 when it finds none
  diff           the nodes, status, property values and problems that differ between two builds,
                 or between a .dtb and a live tree; exits with 1 when they differ
  explain        the devicetree errors in a Zephyr build log, or the lines of a kernel log or of
                 dt-validate's output that name nodes, from stdin with - or when piped; on
                 ssh:HOST its kernel log
  lsp            the language server for editors, on stdin and stdout, for Zephyr builds and
                 the .dtb files of kernel builds
  help           this text

options:
  --build DIR    the build, application directory, .dtb, devicetree file or live tree to read
                 (default: .)
  --dtb DTB      alias for --build; beside a live tree, the .dtb of its kernel build, for its
                 files, bindings and drivers
  --log FILE     a build log or kernel log for node, problems and the Problems panel (default:
                 the build's build.log; in the explorer, a live tree's kernel log)
  --at FILE:LINE open on the node, and the property, that this line of a source file writes
  --prop NAME    with node: also what the binding says of this property, and its macros
  --all          with node: every node, in file order
  --json         print the report as JSON
  --format NAME  html or svg prints the coloured text as a web page or a picture, to redirect into
                 a file; with problems, github prints one GitHub Actions annotation per problem
  --color WHEN   colour the text: auto (on a terminal, the default), always or never
  -h, --help     this text
  -V, --version  the version
",
        env!("CARGO_PKG_VERSION")
    )
}

/// The command line: a command (empty for the explorer), its words and its options.
#[derive(Default)]
struct Args {
    cmd: String,
    words: Vec<OsString>,
    build: Option<PathBuf>,
    /// The live tree a command reads when `--build` names its kernel build's dtb.
    live: Option<String>,
    log: Option<PathBuf>,
    at: Option<(PathBuf, usize)>,
    prop: Option<String>,
    json: bool,
    all: bool,
    github: bool,
    /// `--format html` or `svg`.
    export: Option<Format>,
    /// `--color`: `None` for auto.
    color: Option<bool>,
    /// `-V`, `--version`: print the version and stop.
    version: bool,
}

const COMMANDS: [&str; 9] = [
    "node", "problems", "pins", "board", "find", "diff", "explain", "lsp", "help",
];

/// The arguments after the program name; `None` asks for the help.
fn parse(raw: Vec<OsString>) -> anyhow::Result<Option<Args>> {
    let mut a = Args::default();
    let mut raw = raw.into_iter().peekable();
    if let Some(c) = raw
        .peek()
        .and_then(|c| c.to_str())
        .filter(|c| COMMANDS.contains(c))
    {
        a.cmd = c.to_string();
        raw.next();
    }
    let mut given = Vec::new();
    while let Some(w) = raw.next() {
        let flag = w.to_str().filter(|f| f.starts_with('-') && *f != "-");
        let Some(flag) = flag else {
            a.words.push(w);
            continue;
        };
        let mut value = || raw.next().with_context(|| format!("{flag} needs a value"));
        match flag {
            "-h" | "--help" => return Ok(None),
            "-V" | "--version" => {
                a.version = true;
                return Ok(Some(a));
            }
            "--build" | "--dtb" => a.build = Some(value()?.into()),
            "--log" => a.log = Some(value()?.into()),
            "--at" => {
                let v = value()?.to_string_lossy().into_owned();
                fn split(s: &str) -> Option<(&str, usize)> {
                    s.rsplit_once(':')
                        .and_then(|(f, l)| Some((f, l.parse().ok()?)))
                }
                // An editor's FILE:LINE:COLUMN loses the column.
                let at = split(&v).map(|(f, l)| split(f).unwrap_or((f, l)));
                let at = at.map(|(f, l)| (f.into(), l));
                a.at = Some(at.with_context(|| format!("--at takes FILE:LINE, not {v}"))?);
            }
            "--prop" => a.prop = Some(value()?.to_string_lossy().into()),
            "--json" => a.json = true,
            "--color" => {
                a.color = match value()?.to_string_lossy() {
                    w if w == "auto" => None,
                    w if w == "always" => Some(true),
                    w if w == "never" => Some(false),
                    w => bail!("--color takes auto, always or never, not {w}"),
                }
            }
            "--all" => a.all = true,
            "--format" => {
                let f = value()?.to_string_lossy().into_owned();
                (a.github, a.export) = match f.as_str() {
                    "github" => (true, None),
                    "html" => (false, Some(Format::Html)),
                    "svg" => (false, Some(Format::Svg)),
                    _ => bail!("unknown format {f}: the formats are github, html and svg"),
                }
            }
            _ => bail!("unknown option {flag}"),
        }
        given.push(if flag == "--dtb" { "--build" } else { flag }.to_string());
    }
    let (takes, words): (&[&str], _) = match a.cmd.as_str() {
        "" => (&["--log", "--at", "--build"], 0..=1),
        "node" if a.all => (
            &["--prop", "--log", "--build", "--json", "--all", "--color"],
            0..=0,
        ),
        "node" => (&["--prop", "--log", "--build", "--json", "--color"], 1..=1),
        "find" => (&["--build", "--json", "--color"], 1..=usize::MAX),
        "explain" => (&["--build", "--json", "--color"], 0..=1),
        "problems" => (&["--log", "--build", "--json", "--color"], 0..=0),
        "diff" => (&["--json", "--color"], 2..=2),
        "help" => return Ok(None),
        "lsp" => (&[], 0..=0),
        _ => (&["--build", "--json", "--color"], 0..=0),
    };
    let cmd = if a.cmd.is_empty() { NAME } else { &a.cmd };
    // Every command that prints a report as JSON prints it as HTML or SVG too.
    let format: &[&str] = if takes.contains(&"--json") {
        &["--format"]
    } else {
        &[]
    };
    let takes = [takes, format].concat();
    // A command that reads one tree takes a live one as a word, `pins ssh:HOST`, and --build
    // beside it as the dtb of its kernel build, as the explorer does.
    let live = |w: &OsString| dtective::live::source(Path::new(w)).map(String::from);
    if let Some(i) = a.words.iter().position(|w| live(w).is_some())
        && match a.cmd.as_str() {
            "" => a.build.is_some(),
            c => ["node", "problems", "pins", "board", "find", "explain"].contains(&c),
        }
    {
        let w = a.words.remove(i);
        match a.build {
            Some(_) => a.live = live(&w),
            None => a.build = Some(w.into()),
        }
    }
    if a.json && (a.github || a.export.is_some()) {
        bail!("{cmd} takes --json or --format, not both");
    }
    if a.github && a.cmd != "problems" {
        bail!("{cmd} takes no --format github: it is for problems");
    }
    if let Some(f) = given.iter().find(|f| !takes.contains(&f.as_str())) {
        bail!("{cmd} takes no {f}");
    }
    let blank = |w: &OsString| w.to_string_lossy().trim().is_empty();
    if !words.contains(&a.words.len()) || a.cmd == "find" && a.words.iter().all(blank) {
        match (a.words.len(), a.cmd.as_str()) {
            (_, "diff") => bail!("diff needs two builds"),
            (_, "find") => bail!("find needs a text"),
            (0, _) => bail!("{cmd} needs a node label or path"),
            (_, "node") if a.all => bail!("node --all takes no node"),
            _ if *words.end() == 0 => bail!("{cmd} takes no path: use --build DIR"),
            (_, w) => bail!(
                "{cmd} takes {}",
                if w == "node" {
                    "one node"
                } else {
                    "one path at most"
                }
            ),
        }
    }
    // The file always holds the colours.
    if let Some(f) = a.export {
        let _ = EXPORT.set(f);
        a.color = Some(true);
    }
    Ok(Some(a))
}

fn main() -> ExitCode {
    let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Not in the help: the Zephyr module puts it in front of every compile and link.
    if raw.first().is_some_and(|c| c == "wrap") {
        std::process::exit(wrap(raw));
    }
    let args = match parse(raw) {
        Ok(Some(a)) if a.version => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(Some(a)) => a,
        Ok(None) => {
            print!("{}", tui::text::help(Ink::stdout(None), &help()));
            return ExitCode::SUCCESS;
        }
        Err(e) => return fail(e),
    };
    match run(args) {
        Ok(code) => code,
        // The command line was right, so the help would only bury the error.
        Err(e) => {
            eprintln!("{NAME}: {e:#}");
            match e.downcast_ref::<dtective::live::NeedsRoot>() {
                Some(_) => ExitCode::FAILURE,
                None => ExitCode::from(ERROR),
            }
        }
    }
}

/// An error, as distinct from the 1 of `problems` and `diff`.
const ERROR: u8 = 2;

/// A usage error, then the help, on stderr.
fn fail(e: anyhow::Error) -> ExitCode {
    eprint!("{NAME}: {e:#}\n\n{}", help());
    ExitCode::from(ERROR)
}

/// The build `--build` names, else the current directory, scanned and checked when `check`.
fn load(a: &Args, check: bool) -> anyhow::Result<Project> {
    let (dir, cfg) = (
        a.build.clone().unwrap_or(".".into()),
        dtective::config::Zephyr::load_default()?,
    );
    let mut p = match &a.live {
        Some(l) => Project::with_live(dtective::live::Live::read(l)?, &dir, &cfg)?,
        None => Project::open(&dir, a.log.clone(), &cfg)?,
    };
    p.log = a.log.clone().or(p.log);
    // --json gives it in each report's `no_origins`.
    if let Some(why) = p.no_origins.as_ref().filter(|_| !a.json) {
        eprintln!("{NAME}: {why}; the tree is read from the blob, without file:line origins");
    }
    if check {
        p.scan();
        p.check_all();
    }
    Ok(p)
}

/// A report as `--json` prints it: first the kind of `tree` it was made from, as
/// [`Project::tree_kind`] names it, and why a kernel tree was read from its blob when it was. A
/// node report's `kind` is the node's.
#[derive(serde::Serialize)]
struct Tagged<'a, K, N, T> {
    tree: K,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_origins: Option<N>,
    #[serde(flatten)]
    report: &'a T,
}

fn tagged<'a, 'p, T>(p: &'p Project, report: &'a T) -> Tagged<'a, &'static str, &'p str, T> {
    let (tree, no_origins) = (p.tree_kind(), p.no_origins.as_deref());
    Tagged {
        tree,
        no_origins,
        report,
    }
}

/// `--format html` or `svg`, which `print` and `links` follow.
static EXPORT: OnceLock<Format> = OnceLock::new();

/// `value` as JSON when `json`, else `text`, as a file with `--format html` or `svg`. A reader
/// that stops early, as `head` does, is not an error.
fn print<T: serde::Serialize>(json: bool, value: &T, text: impl FnOnce() -> String) {
    let out = match (json, EXPORT.get()) {
        (true, _) => serde_json::to_string_pretty(value).expect("reports serialize") + "\n",
        (_, Some(f)) => f.file(&tui::export::ansi(&text())),
        _ => text(),
    };
    let _ = std::io::stdout().write_all(out.as_bytes());
}

/// `text` with each `file:line` of a file that exists as an OSC 8 hyperlink to the file, when
/// stdout is a terminal and no `--format` asks for a file; a relative file is in `root`. Colour
/// codes are passed over.
fn links(root: Option<&Path>, text: String) -> String {
    if EXPORT.get().is_some() || !std::io::stdout().is_terminal() {
        return text;
    }
    let place =
        regex::Regex::new(r"\x1b\[[\d;]*m|((?:[A-Za-z]:)?[\w./\\@+-]+):\d+").expect("valid regex");
    let full = |f: &str| root.map_or(PathBuf::from(f), |r| r.join(f));
    let link = |c: &regex::Captures| match c.get(1).map(|f| dunce::canonicalize(full(f.as_str()))) {
        Some(Ok(f)) if f.is_file() => format!(
            "\x1b]8;;{}\x1b\\{}\x1b]8;;\x1b\\",
            lsp::uri(&f).as_str(),
            &c[0]
        ),
        _ => c[0].to_string(),
    };
    place.replace_all(&text, link).into_owned()
}

fn run(a: Args) -> anyhow::Result<ExitCode> {
    match a.cmd.as_str() {
        "" => {
            let arg = a.words.first().map(PathBuf::from).or(a.build.clone());
            let arg = arg.unwrap_or(".".into());
            let cfg = tui::config::Config::load_default()?;
            // --build beside a live tree gives it that kernel build's context.
            let mut p = match (&a.live, &a.build) {
                (Some(l), Some(dtb)) => {
                    let l = dtective::live::Live::read(l)?;
                    Project::with_live(l, dtb, &cfg.zephyr)?
                }
                _ => Project::open(&arg, a.log.clone(), &cfg.zephyr)?,
            };
            // A live tree's kernel log, unless --log names one.
            p.log = a.log.or(p.log);
            if let (None, Some(l)) = (&p.log, &mut p.live) {
                l.read_log(true);
            }
            let mut app = tui::App::with(p, cfg);
            if let Some((file, line)) = a.at {
                app.go_to_line(&file, line);
            }
            // An error once the explorer runs is not a usage error.
            if let Err(e) = tui::run(app) {
                eprintln!("{NAME}: {e:#}");
                return Ok(ExitCode::from(ERROR));
            }
        }
        "node" => {
            let mut p = load(&a, true)?;
            dtective::linux_used::load(&mut p);
            let (prop, problems) = (a.prop.as_deref(), report::problems(&p));
            if a.all {
                let r: Vec<_> = (p.merged.walk())
                    .map(|n| report::node(&p, n, prop, &problems))
                    .collect();
                let json: Vec<_> = r.iter().map(|r| tagged(&p, r)).collect();
                print(a.json, &json, || {
                    let ink = Ink::stdout(a.color);
                    let text = r.iter().map(|r| tui::text::node(ink, &p, r, prop));
                    links(p.root.as_deref(), text.collect::<Vec<_>>().join("\n"))
                });
                return Ok(ExitCode::SUCCESS);
            }
            let name = a.words[0].to_string_lossy();
            let tree =
                (p.live.as_ref()).map_or_else(|| dtective::slashed(&p.dts), |l| l.source.clone());
            let n = (p.find(&name)).with_context(|| format!("no node {name} in {tree}"))?;
            let r = report::node(&p, n, prop, &problems);
            print(a.json, &tagged(&p, &r), || {
                links(
                    p.root.as_deref(),
                    tui::text::node(Ink::stdout(a.color), &p, &r, prop),
                )
            });
        }
        "problems" => {
            let p = load(&a, true)?;
            let r = report::problems(&p);
            print(a.json, &tagged(&p, &r), || match a.github {
                true => tui::text::github(&p, &r),
                false => links(
                    p.root.as_deref(),
                    tui::text::problems(Ink::stdout(a.color), &r),
                ),
            });
            if r.rows.iter().any(|r| r.severity == Severity::Error) {
                return Ok(ExitCode::FAILURE);
            }
        }
        "pins" => {
            let p = load(&a, false)?;
            let r = report::pins(&p, &|_| true);
            if a.json {
                if let Some(on) = report::no_debugfs(&p) {
                    eprintln!(
                        "{NAME}: /sys/kernel/debug cannot be read{on}: pins show as the tree claims them"
                    );
                }
                for note in report::pin_notes(&p) {
                    eprintln!("{NAME}: {note}");
                }
            }
            let json: Vec<_> = r.iter().map(|r| tagged(&p, r)).collect();
            print(a.json, &json, || {
                links(
                    p.root.as_deref(),
                    tui::text::pins(Ink::stdout(a.color), &p, &r),
                )
            });
        }
        "board" => {
            let p = load(&a, false)?;
            let r = report::board(&p, &|_| true);
            print(a.json, &tagged(&p, &r), || {
                tui::text::board(Ink::stdout(a.color), &p, &r)
            });
        }
        "find" => {
            let p = load(&a, false)?;
            let words: Vec<_> = a.words.iter().map(|w| w.to_string_lossy()).collect();
            let r = report::find(&p, &words.join(" "));
            let json: Vec<_> = r.iter().map(|r| tagged(&p, r)).collect();
            print(a.json, &json, || {
                tui::text::find(Ink::stdout(a.color), &p, &r)
            });
            if r.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        "diff" => {
            let [x, y] = [0, 1].map(|i| Some(a.words[i].clone().into()));
            let [x, y] = [x, y].map(|build| Args {
                build,
                json: a.json,
                ..Args::default()
            });
            // Against a live tree neither is checked: their dtc messages would differ by flags
            // only. A kernel tree keeps the references its source writes, so the live tree's
            // numbers compare by the nodes they point at.
            let live = [&x, &y].map(|a| a.build.as_deref().and_then(dtective::live::source));
            let live = live.iter().any(Option::is_some);
            let (x, y) = (load(&x, !live)?, load(&y, !live)?);
            if let Some(p) = [&x, &y].into_iter().find(|p| live && p.zephyr()) {
                let shown = dtective::slashed(&p.dts);
                bail!("diff with a live tree takes a .dtb: {shown} is not one");
            }
            let r = report::diff(&x, &y);
            let tree = [x.tree_kind(), y.tree_kind()];
            let why = [x.no_origins.as_deref(), y.no_origins.as_deref()];
            let no_origins = why.iter().any(Option::is_some).then_some(why);
            let json = Tagged {
                tree,
                no_origins,
                report: &r,
            };
            print(a.json, &json, || {
                links(y.root.as_deref(), tui::text::diff(Ink::stdout(a.color), &r))
            });
            if !r.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        "lsp" => {
            let (conn, io) = lsp_server::Connection::stdio();
            lsp::run(conn)?;
            io.join()?;
        }
        _ => explain(a)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// `wrap [--build DIR] -- COMMAND...`: run a compiler or linker and pass its output on unchanged.
/// When it fails on a devicetree error, explain the error below its output, checked against the
/// build in DIR. Returns the command's exit code, so the build fails or passes as without dtective.
fn wrap(raw: Vec<OsString>) -> i32 {
    let mut raw = raw.into_iter().skip(1);
    let mut dir = None;
    loop {
        match raw.next() {
            Some(w) if w == "--" => break,
            Some(w) if w == "--build" => dir = raw.next().map(PathBuf::from),
            w => {
                let w = w.map(|w| format!(", not {}", w.to_string_lossy()));
                eprintln!(
                    "{NAME} wrap takes [--build DIR] -- COMMAND{}",
                    w.unwrap_or_default()
                );
                return ERROR.into();
            }
        }
    }
    let cmd: Vec<OsString> = raw.collect();
    let Some((program, args)) = cmd.split_first() else {
        eprintln!("{NAME} wrap needs a command after --");
        return ERROR.into();
    };
    // Only stderr is held: diagnostics go there, and stdout is passed straight through.
    let out = std::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::piped())
        .output();
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{NAME} wrap: cannot run {}: {e}", program.to_string_lossy());
            return 127;
        }
    };
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(&out.stderr);
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&out.status).map_or(1, |s| 128 + s);
    #[cfg(not(unix))]
    let signal = 1;
    let code = out.status.code().unwrap_or(signal);
    let log = String::from_utf8_lossy(&out.stderr);
    if code == 0 || !(log.contains("__device_dts_ord_") || log.contains("DT_")) {
        return code;
    }
    let dir = dir.unwrap_or(".".into());
    let ctx = dtective::explain::Context::load(&dir);
    let r = report::build_log(NAME.to_string(), &log, &dir, &ctx);
    if !r.errors.is_empty() {
        // Coloured always, as Zephyr has gcc colour its messages: ninja takes the colour out when its
        // output is not a terminal.
        let on = std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        let ink = Ink::stdout(Some(on));
        let _ = write!(stderr, "\n{}", tui::text::wrapped(ink, &r));
    }
    code
}

/// The start of the log stdin holds without `-`: nothing read yet from a pipe or a file with data,
/// the first bytes of a socket that sends some within a second (Node hands a child a socket). A
/// terminal, `/dev/null` or a socket that an agent's shell leaves open hold none.
fn piped() -> Option<Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        use std::os::unix::fs::FileTypeExt;
        let fd = std::io::stdin().as_fd().try_clone_to_owned().ok()?;
        let meta = std::fs::File::from(fd.try_clone().ok()?).metadata().ok()?;
        if meta.file_type().is_socket() {
            let mut s = std::os::unix::net::UnixStream::from(fd);
            let mut first = vec![0; 1 << 16];
            let n = s.set_read_timeout(Some(std::time::Duration::from_secs(1)));
            let n = n.and_then(|()| s.read(&mut first));
            let _ = s.set_read_timeout(None);
            first.truncate(n.ok()?);
            return (!first.is_empty()).then_some(first);
        }
        (meta.file_type().is_fifo() || (meta.is_file() && meta.len() > 0)).then(Vec::new)
    }
    #[cfg(not(unix))]
    (!std::io::stdin().is_terminal()).then(Vec::new)
}

/// `explain [--build DIR] [FILE | -]`: decode the devicetree errors in a build log, checked against
/// the build in DIR (default: the current directory), or the lines of a kernel log that name nodes
/// of a kernel tree, a blob or a live tree, whose own log it reads when given none. Reads stdin for
/// `-`, or when no file is given and stdin is a pipe, a file or a socket that sends. Finding
/// errors is not a failure.
fn explain(a: Args) -> anyhow::Result<()> {
    let dir = a.build.clone().unwrap_or(".".into());
    let kernel = a.live.is_some() || !dtective::project::for_zephyr(&dir);
    let mut p = kernel.then(|| load(&a, false)).transpose()?;
    let what = match kernel {
        true => "a kernel log: name its file, pipe dmesg into it, or give -",
        false => "a build log: name its file, pipe the build into it, or give -",
    };
    let live = p.as_mut().and_then(|p| p.live.as_mut());
    let (name, bytes) = match a.words.first() {
        Some(f) if f != "-" => {
            let f = PathBuf::from(f);
            let bytes = std::fs::read(&f).with_context(|| dtective::slashed(&f))?;
            (dtective::slashed(&f), bytes)
        }
        word => match (word.is_some().then(Vec::new).or_else(piped), live) {
            (Some(mut bytes), _) => {
                std::io::stdin()
                    .read_to_end(&mut bytes)
                    .context("reading stdin")?;
                ("stdin".to_string(), bytes)
            }
            (None, Some(l)) => {
                l.read_log(true);
                let log = l.log.clone().expect("just read");
                let log = log.map_err(|e| anyhow::anyhow!("{e}"));
                (
                    "dmesg".into(),
                    log.context("reading the kernel log")?.into_bytes(),
                )
            }
            (None, None) => bail!("explain waits for {what}"),
        },
    };
    let text = String::from_utf8_lossy(&bytes);
    let Some(mut p) = p else {
        let ctx = dtective::explain::Context::load(&dir);
        let r = report::build_log(name, &text, &dir, &ctx);
        // No tree when no build was found to check the log against.
        let tree = (!ctx.dts.as_os_str().is_empty()).then_some("zephyr");
        let json = Tagged {
            tree,
            no_origins: None::<&str>,
            report: &r,
        };
        print(a.json, &json, || {
            links(None, tui::text::explain(Ink::stdout(a.color), &r))
        });
        return Ok(());
    };
    // The pin conflicts the log's refused claims are checked against; dtc is not run.
    drop(p.check());
    let (mut errors, unmatched) = dtective::dmesg::explain(&text, &p);
    errors.extend(dtective::schema::explained(&text, &p));
    errors.sort_by_key(|e| e.line);
    let r = report::BuildLog {
        log: name,
        note: None,
        errors,
        unmatched: Some(unmatched),
    };
    print(a.json, &tagged(&p, &r), || {
        links(None, tui::text::explain(Ink::stdout(a.color), &r))
    });
    Ok(())
}
