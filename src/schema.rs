//! The kernel's schema check of a tree: dtschema's `dt-validate` on a kernel build's `.dtb`, as
//! `make CHECK_DTBS=y` runs it, against the build's `processed-schema.json`, and its messages.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;

use crate::check::{Check, Problem, Severity};
use crate::explain::{Explained, Fix, Loc};
use crate::kernel::{self, Kernel};
use crate::project::Project;
use crate::source::{Doc, Node};

/// Where a kernel build keeps its bindings, in the source tree, and its processed schema.
const BINDINGS: &str = "Documentation/devicetree/bindings";

/// One message of `dt-validate`: the first line names the blob, the node and the property, the
/// lines below it, each indented by a tab, the schema it came from and what else it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// 1-based line of the first line in the text.
    pub line: usize,
    /// The blob as `dt-validate` names it, such as `arch/arm/boot/dts/st/stm32mp135f-dk.dtb`.
    pub dtb: String,
    /// The node's name, such as `adc@48004000`, or its full path in a message on a compatible no
    /// schema matches.
    pub node: String,
    /// The node's first compatible, when it has one.
    pub compatible: Option<String>,
    /// Where in the node: child node names, then a property and the indices into its value.
    pub path: Vec<String>,
    pub message: String,
    /// The lines below that are not the schema: the conditions of which one must hold, hints.
    pub detail: Vec<String>,
    /// The schema, as its `$id` (`http://devicetree.org/schemas/...`) or an older dtschema's file.
    pub schema: Option<String>,
}

/// The messages of `dt-validate` in `text`, its stderr or a build log that holds it among other
/// lines, in order.
pub fn parse(text: &str) -> Vec<Message> {
    // `<dtb>: <node> (<compatible>): <path>: <message>`; an older dtschema checked `.dt.yaml`
    // files and named a line and column.
    static HEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(.+?\.(?:dtb|dt\.yaml))(?::\d+:\d+)?: ([^\s:]+)(?: \(([^)\s]*)\))?: (.*)$")
            .unwrap()
    });
    let mut out: Vec<Message> = Vec::new();
    // Whether the lines below a message still belong to it.
    let mut open = false;
    for (i, line) in text.lines().enumerate() {
        if let (Some(last), Some(more), true) = (out.last_mut(), line.strip_prefix('\t'), open) {
            let more = more.trim();
            match ["from schema $id: ", "From schema: "]
                .iter()
                .find_map(|s| more.strip_prefix(s))
            {
                Some(s) => last.schema = Some(s.to_string()),
                // A condition that fails in turn is a line of its own, file and node again.
                None => last.detail.push(match HEAD.captures(more) {
                    Some(c) => c[4].to_string(),
                    None => more.to_string(),
                }),
            }
            continue;
        }
        // Any other line ends the message; dtc names the blob too, when a message of its own has
        // no source line.
        let c = HEAD.captures(line.trim_end());
        let Some(c) = c.filter(|c| !matches!(&c[2], "Warning" | "ERROR")) else {
            open = false;
            continue;
        };
        open = true;
        let rest = &c[4];
        // The path is the run of `name:` before the message, which has no space or quote in it.
        let (path, message) = match rest.split_once(": ") {
            Some((p, m)) if !p.contains([' ', '\'', '"']) => {
                (p.split(':').map(Into::into).collect(), m)
            }
            _ => (Vec::new(), rest),
        };
        out.push(Message {
            line: i + 1,
            dtb: c[1].to_string(),
            node: c[2].to_string(),
            compatible: c.get(3).map(|m| m.as_str().to_string()),
            path,
            message: message.to_string(),
            detail: Vec::new(),
            schema: None,
        });
    }
    out
}

/// The messages as warnings on the nodes and properties of `doc`, the tree `dt-validate` checked,
/// in its order; each names its schema as a file of `source`, the kernel source tree, when it is
/// one of the kernel's own.
pub fn problems(doc: &Doc, messages: &[Message], source: &Path) -> Vec<Problem> {
    let all: Vec<&Node> = doc.walk().collect();
    // dt-validate goes through the tree in order, so of nodes with one name the next one is meant.
    let mut at = 0;
    let mut out = Vec::new();
    for m in messages {
        let first = |fits: &dyn Fn(&Node) -> bool| {
            let found: Vec<usize> = (0..all.len()).filter(|&i| fits(all[i])).collect();
            found.iter().find(|&&i| i >= at).or(found.first()).copied()
        };
        let named = |n: &Node| n.name == m.node;
        let compatible = |n: &Node| named(n) && n.compatibles().next() == m.compatible.as_deref();
        let found = match m.node.starts_with('/') && m.node != "/" {
            true => all.iter().position(|n| n.path == m.node),
            false => first(&compatible).or_else(|| first(&named)),
        };
        // A node the tree does not have is shown on the root, its name and path in the message.
        let root = || all.iter().position(|n| n.path == "/");
        let Some(i) = found.or_else(root) else {
            continue;
        };
        let mut n = all[i];
        let mut rest = match found {
            Some(_) => &m.path[..],
            None => &[][..],
        };
        at = found.unwrap_or(at);
        // Down the child nodes the path names, then the property.
        while let Some(c) = rest
            .first()
            .and_then(|r| n.children.iter().find(|c| &c.name == r))
        {
            (n, rest) = (c, &rest[1..]);
        }
        let prop = rest.first().and_then(|r| n.prop(r));
        let message = |path: &[String]| match path {
            [] => m.message.clone(),
            _ => format!("{}: {}", path.join(":"), m.message),
        };
        let message = match found {
            Some(_) => message(rest),
            None => format!("{}: {}", m.node, message(&m.path)),
        };
        let schema = m.schema.as_deref().map(|s| shown(s, source));
        let mut why = match &schema {
            Some(s) => format!("dt-validate checks the node against {s}."),
            None => "dt-validate reports this.".into(),
        };
        if !m.detail.is_empty() {
            why = format!("{why} {}", m.detail.join("; "));
        }
        let at = prop.map_or(&n.origin, |p| &p.origin).clone();
        let place = match &at {
            Some(o) => format!("{}:{}", crate::slashed(&o.file), o.line),
            None => "the source of the tree".into(),
        };
        out.push(Problem {
            severity: Severity::Warning,
            kind: Check::Schema,
            node: n.path.clone(),
            property: prop.map(|p| p.name.clone()),
            message,
            why,
            fix: format!("change {} as the message says, in {place}", n.path),
            at,
            row: prop.map_or(n.row, |p| p.row),
            edit: None,
            chain: Vec::new(),
        });
    }
    out
}

/// The messages of `dt-validate` that a build log such as `make CHECK_DTBS=y` gives holds for the
/// blob of `p`, those that name its file or all of them when the log checked one blob only, with
/// the problems they give on its tree.
pub fn logged(log: &str, p: &Project) -> Vec<(Message, Problem)> {
    let blob = (p.live.as_ref()).and_then(|l| l.build.as_deref());
    let name = blob
        .unwrap_or(&p.dts)
        .file_name()
        .map(|n| n.to_string_lossy());
    let name = name.as_deref().map(|n| n.trim_end_matches(".dtb"));
    let ours = |m: &Message| {
        let dtb = m.dtb.rsplit('/').next().unwrap_or_default();
        Some(dtb.trim_end_matches(".dtb").trim_end_matches(".dt.yaml")) == name
    };
    let messages = parse(log);
    let one = messages.windows(2).all(|w| w[0].dtb == w[1].dtb);
    let messages: Vec<Message> = messages.into_iter().filter(|m| one || ours(m)).collect();
    let source = p.root.clone().unwrap_or_default();
    let found = problems(&p.merged, &messages, &source);
    messages.into_iter().zip(found).collect()
}

/// [`logged`] as `explain` shows a kernel log's lines: each message with the lines below it, the
/// node it names and the line of the tree to change.
pub fn explained(log: &str, p: &Project) -> Vec<Explained> {
    let lines: Vec<&str> = log.lines().collect();
    let found = logged(log, p).into_iter().map(|(m, q)| {
        let below = lines[m.line..].iter().take_while(|l| l.starts_with('\t'));
        let raw = std::iter::once(&lines[m.line - 1]).chain(below);
        let node = p.merged.find_path(&q.node);
        let fix = (q.at.as_ref()).map(|o| Fix {
            what: q.fix.clone(),
            at: Loc::read(&p.full(&o.file), o.line),
        });
        Explained {
            line: m.line,
            raw: raw.map(|l| l.trim_end().to_string()).collect(),
            symbol: m.node,
            meaning: q.message,
            node: Some(q.node.clone()),
            labels: node.map_or(Vec::new(), |n| n.labels.clone()),
            prop: q.property,
            used_at: None,
            checks: Vec::new(),
            fix,
            severity: Some(q.severity),
            pin: None,
        }
    });
    found.collect()
}

/// A schema as the kernel source tree `source` has it, else as `dt-validate` names it.
fn shown(schema: &str, source: &Path) -> String {
    let file = schema.strip_prefix("http://devicetree.org/schemas/");
    let file = file.map(|f| format!("{BINDINGS}/{f}"));
    match file.filter(|f| source.join(f).is_file()) {
        Some(f) => f,
        None => match schema.find(BINDINGS) {
            Some(i) => schema[i..].to_string(),
            None => schema.to_string(),
        },
    }
}

/// How to check a kernel build's blob against its schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validate {
    pub program: PathBuf,
    pub bindings: PathBuf,
    pub schema: PathBuf,
    pub dtb: PathBuf,
}

/// How to check `dtb` of `k` with the `dt-validate` in `path` (PATH's value), else the line that
/// says what is missing and the command that gives it.
pub fn validate(k: &Kernel, dtb: &Path, path: &std::ffi::OsStr) -> Result<Validate, String> {
    let program = std::env::split_paths(path)
        .flat_map(|d| [d.join("dt-validate"), d.join("dt-validate.exe")])
        .find(|p| p.is_file())
        .ok_or("dt-validate not on PATH: pip install dtschema")?;
    let schema = k.dir.join(BINDINGS).join("processed-schema.json");
    if !schema.is_file() {
        // Linux 6.11 and later build the schema alone. Older kernels build it only after every
        // binding passes the meta-schema, which those of 5.10 fail with dtschema 2026.12, so the
        // line names the program that makes it.
        let makefile = std::fs::read_to_string(k.source.join("Makefile")).unwrap_or_default();
        let how = match makefile.contains("\ndt_binding_schemas:") {
            true => kernel::make(k, "dt_binding_schemas"),
            false => {
                let dir = crate::slashed(schema.parent().unwrap_or(&k.dir));
                let bindings = crate::slashed(&k.source.join(BINDINGS));
                format!(
                    "mkdir -p {dir} && dt-mk-schema -j -u -o {dir}/processed-schema.json {bindings}"
                )
            }
        };
        return Err(format!("processed-schema.json not built: {how}"));
    }
    let bindings = k.source.join(BINDINGS);
    let dtb = dtb.to_path_buf();
    Ok(Validate {
        program,
        bindings,
        schema,
        dtb,
    })
}

impl Validate {
    /// Run `dt-validate` with the flags Kbuild gives it and check `doc`, the tree of the blob, with
    /// its messages; the kernel source tree names their schemas.
    pub fn run(&self, doc: &Doc, source: &Path) -> Result<Vec<Problem>, String> {
        // From the blob's folder, so that the messages name it without the folders above.
        let dir = self.dtb.parent().unwrap_or(Path::new("."));
        let out = Command::new(&self.program)
            .arg("-m")
            .arg("-u")
            .arg(&self.bindings)
            .arg("-p")
            .arg(&self.schema)
            .arg(self.dtb.file_name().unwrap_or_default())
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stderr);
        let messages = parse(&text);
        if !out.status.success() && messages.is_empty() {
            let last = text.lines().rfind(|l| !l.trim().is_empty());
            return Err(last.unwrap_or("no output").trim().to_string());
        }
        Ok(problems(doc, &messages, source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::parse as dts;

    /// Lines written after those dt-validate (dtschema 2026.12) prints with `make CHECK_DTBS=y` on
    /// Linux 7.3 dtbs, among the other lines of the build log.
    const LOG: &str = "  DTC [C] arch/arm/boot/dts/st/b.dtb
arch/arm/boot/dts/st/b.dtb: adc@48004000 (st,stm32mp13-adc-core): adc@0:interrupts: 0 was expected
\tfrom schema $id: http://devicetree.org/schemas/iio/adc/st,stm32-adc.yaml
arch/arm/boot/dts/st/b.dtb: adc@48003000 (st,stm32mp13-adc-core): adc@0:interrupts: 0 was expected
\tfrom schema $id: http://devicetree.org/schemas/iio/adc/st,stm32-adc.yaml
arch/arm/boot/dts/st/b.dtb: Warning (unique_unit_address): /soc/x@0: duplicate unit-address
arch/arm/boot/dts/st/b.dtb: usb@fe800000 (rockchip,rk3399-dwc3): 'extcon' does not match any of the regexes: '^pinctrl-[0-9]+$', '^usb@'
\tfrom schema $id: http://devicetree.org/schemas/usb/rockchip,dwc3.yaml
arch/arm/boot/dts/st/b.dtb: port@5: media-type: b'copper\\x00' is not of type 'object', 'integer', 'array', 'boolean', 'null'
\tfrom schema $id: http://devicetree.org/schemas/dt-core.yaml
arch/arm/boot/dts/st/b.dtb: /sound: failed to match any schema with compatible: ['vnd,sound']
  DTC [C] arch/arm/boot/dts/st/c.dtb
";

    /// Each message with its blob, node, compatible, path and schema; dtc's own line and the
    /// build's other lines are left out.
    #[test]
    fn messages() {
        let m = parse(LOG);
        let heads: Vec<_> = (m.iter())
            .map(|m| (m.node.as_str(), m.compatible.as_deref(), m.path.join(":")))
            .collect();
        assert_eq!(
            heads,
            [
                (
                    "adc@48004000",
                    Some("st,stm32mp13-adc-core"),
                    "adc@0:interrupts".into()
                ),
                (
                    "adc@48003000",
                    Some("st,stm32mp13-adc-core"),
                    "adc@0:interrupts".into()
                ),
                ("usb@fe800000", Some("rockchip,rk3399-dwc3"), String::new()),
                ("port@5", None, "media-type".into()),
                ("/sound", None, String::new()),
            ]
        );
        assert_eq!(m[0].dtb, "arch/arm/boot/dts/st/b.dtb");
        assert_eq!(m[0].message, "0 was expected");
        assert_eq!(m[2].message.split(": ").count(), 2, "{}", m[2].message);
        let schema = "http://devicetree.org/schemas/iio/adc/st,stm32-adc.yaml";
        assert_eq!(m[0].schema.as_deref(), Some(schema));
        assert_eq!(m[4].schema, None);
        assert!(m.iter().all(|m| m.detail.is_empty()), "{m:?}");
    }

    /// The conditions of a failed `oneOf` and a hint are the message's detail; an older dtschema
    /// checked `.dt.yaml` files and named its schema as a file.
    #[test]
    fn detail_and_old_lines() {
        let log = "b.dtb: gpio@1 (vnd,gpio): hog: 'oneOf' conditional failed, one must be fixed:
\t'input' is a required property
\t'output-low' is a required property
\thint: a hog sets one direction
\tfrom schema $id: http://devicetree.org/schemas/gpio/gpio-hog.yaml
  CC      init/main.o
\tnot part of the message
arch/arm/boot/dts/x.dt.yaml: serial@4000: clocks: [[1, 2]] is too short
\tFrom schema: /src/linux/Documentation/devicetree/bindings/serial/vnd,uart.yaml
";
        let m = parse(log);
        assert_eq!(m.len(), 2, "{m:?}");
        let detail = [
            "'input' is a required property",
            "'output-low' is a required property",
            "hint: a hog sets one direction",
        ];
        assert_eq!(m[0].detail, detail);
        assert_eq!(
            (m[1].dtb.as_str(), m[1].path.as_slice()),
            ("arch/arm/boot/dts/x.dt.yaml", &["clocks".to_string()][..])
        );
        let shown = shown(m[1].schema.as_deref().unwrap(), Path::new("/none"));
        assert_eq!(
            shown,
            "Documentation/devicetree/bindings/serial/vnd,uart.yaml"
        );
    }

    /// Each message lands on its node, the one after the last when two share a name, and on the
    /// child node and property its path names, with the kernel's schema file in its why; one on a
    /// node the tree does not have lands on the root.
    #[test]
    fn on_the_tree() {
        let tree = "/dts-v1/;\n/ {\n\
                    \ta@1 { compatible = \"vnd,a\"; c@0 { interrupts = <1>; }; };\n\
                    \ta@2 { compatible = \"vnd,a\"; c@0 { interrupts = <1>; }; };\n\
                    \tsound { compatible = \"vnd,sound\"; };\n};\n";
        let doc = dts(tree);
        let log = "t.dtb: a@2 (vnd,a): c@0:interrupts: 0 was expected
\tfrom schema $id: http://devicetree.org/schemas/vnd/a.yaml
t.dtb: c@0: interrupts: 1 is not of type 'string'
\tfrom schema $id: http://devicetree.org/schemas/dt-core.yaml
t.dtb: /sound: failed to match any schema with compatible: ['vnd,sound']
t.dtb: sound (vnd,sound): 'oneOf' conditional failed, one must be fixed:
\t'a' is a required property
\t'b' is a required property
t.dtb: gone@9 (vnd,gone): c@0:reg: [[1]] is too short
";
        let src =
            std::env::temp_dir().join(format!("{}-schema-{}", crate::NAME, std::process::id()));
        std::fs::create_dir_all(src.join(BINDINGS).join("vnd")).unwrap();
        std::fs::write(src.join(BINDINGS).join("vnd/a.yaml"), "").unwrap();
        let found = problems(&doc, &parse(log), &src);
        std::fs::remove_dir_all(&src).unwrap();
        let got: Vec<_> = (found.iter())
            .map(|p| {
                (
                    p.node.as_str(),
                    p.property.as_deref(),
                    p.message.as_str(),
                    p.row,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "/a@2/c@0",
                    Some("interrupts"),
                    "interrupts: 0 was expected",
                    3
                ),
                (
                    "/a@2/c@0",
                    Some("interrupts"),
                    "interrupts: 1 is not of type 'string'",
                    3
                ),
                (
                    "/sound",
                    None,
                    "failed to match any schema with compatible: ['vnd,sound']",
                    4
                ),
                (
                    "/sound",
                    None,
                    "'oneOf' conditional failed, one must be fixed:",
                    4
                ),
                ("/", None, "gone@9: c@0:reg: [[1]] is too short", 1),
            ]
        );
        assert!(
            found
                .iter()
                .all(|p| p.severity == Severity::Warning && p.kind == Check::Schema)
        );
        let why =
            "dt-validate checks the node against Documentation/devicetree/bindings/vnd/a.yaml.";
        assert_eq!(found[0].why, why);
        assert!(
            found[1]
                .why
                .ends_with("http://devicetree.org/schemas/dt-core.yaml.")
        );
        assert_eq!(found[2].why, "dt-validate reports this.");
        let why =
            "dt-validate reports this. 'a' is a required property; 'b' is a required property";
        assert_eq!(found[3].why, why);
    }

    /// Without dt-validate on PATH, or the build's processed schema, the line says what is missing
    /// and the command that gives it, the kernel's make target from 6.11 on, else dt-mk-schema;
    /// the stand-in prints its messages for the blob it is given.
    #[cfg(unix)]
    #[test]
    fn missing_and_run() {
        let dir =
            std::env::temp_dir().join(format!("{}-validate-{}", crate::NAME, std::process::id()));
        let st = dir.join("arch/arm/boot/dts/st");
        std::fs::create_dir_all(&st).unwrap();
        let k = Kernel {
            dir: dir.clone(),
            source: dir.join("none"),
            arch: "arm".into(),
        };
        let dtb = st.join("b.dtb");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux");
        let no_tool = validate(&k, &dtb, "".as_ref());
        let old = validate(&k, &dtb, fixtures.as_os_str());
        std::fs::create_dir_all(&k.source).unwrap();
        let makefile = "PHONY += dt_binding_schemas\ndt_binding_schemas:\n";
        std::fs::write(k.source.join("Makefile"), makefile).unwrap();
        let new = validate(&k, &dtb, fixtures.as_os_str());
        std::fs::create_dir_all(dir.join(BINDINGS)).unwrap();
        std::fs::write(dir.join(BINDINGS).join("processed-schema.json"), "{}").unwrap();
        let v = validate(&k, &dtb, fixtures.as_os_str()).unwrap();
        let doc = dts("/dts-v1/;\n/ {\n\tn { linux,phandle = <7>; };\n};\n");
        let found = v.run(&doc, &k.source);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            no_tool,
            Err("dt-validate not on PATH: pip install dtschema".into())
        );
        let (b, s) = (
            crate::slashed(&dir.join(BINDINGS)),
            crate::slashed(&k.source),
        );
        let mk = format!("mkdir -p {b} && dt-mk-schema -j -u -o {b}/processed-schema.json");
        let mk = format!("processed-schema.json not built: {mk} {s}/{BINDINGS}");
        assert_eq!(old, Err(mk));
        let make = format!(
            "make -C {} ARCH=arm dt_binding_schemas",
            crate::slashed(&dir)
        );
        assert_eq!(new, Err(format!("processed-schema.json not built: {make}")));
        let found = found.unwrap();
        let got: Vec<_> = found
            .iter()
            .map(|p| (p.node.as_str(), p.message.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("/", "'model' is a required property"),
                ("/n", "linux,phandle: 7 is not of type 'string'"),
            ]
        );
    }
}
