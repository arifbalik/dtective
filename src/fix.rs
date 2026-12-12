//! The exact fix of a problem written into the text of the application's overlay, in an override
//! block for its node: what `f` writes in the terminal and what the editor's quick fix applies.

use crate::check;
use crate::source::{self, Doc, Node};

/// A property change; `value: None` removes the property.
struct Edit {
    /// The merged node's path.
    node: String,
    name: String,
    value: Option<String>,
}

impl Edit {
    fn statement(&self) -> String {
        match &self.value {
            None => format!("/delete-property/ {};", self.name),
            Some(v) if v.is_empty() => format!("{};", self.name),
            Some(v) => format!("{} = {v};", self.name),
        }
    }
}

/// The node `m` of an edited file is the merged node `n`: same path, `&label` or `&{/path}`, or a label.
fn same(m: &Node, n: &Node) -> bool {
    let r = m.path.strip_prefix('&').map(|r| r.trim_matches(['{', '}']));
    m.path == n.path
        || r.is_some_and(|r| r == n.path || n.labels.iter().any(|l| l == r))
        || m.labels.iter().any(|l| n.labels.contains(l))
}

/// `text`, the overlay's text, with `edit`, the fix of a problem on the merged node `node`, written
/// into it; `None` when the merged tree lacks the node the fix names, when the text has a syntax
/// error, such as a block left open while typing, or when the overlay already holds the rename.
pub fn fixed(merged: &Doc, node: &str, edit: &check::Edit, text: &str) -> Option<String> {
    let doc = source::parse(text);
    if !doc.errors.is_empty() {
        return None;
    }
    let edits = match edit {
        check::Edit::Enable(node) => vec![Edit {
            node: node.clone(),
            name: "status".into(),
            value: Some("\"okay\"".into()),
        }],
        check::Edit::Rename { from, to } => {
            let n = merged.find_path(node)?;
            let mine: Vec<&Node> = doc.walk().filter(|m| same(m, n)).collect();
            let has = |name| mine.iter().rev().find_map(|m| m.prop(name));
            let gone = Edit {
                node: node.into(),
                name: from.clone(),
                value: None,
            };
            match (has(from), has(to)) {
                (None, Some(_)) => return None,
                // The value the overlay already gives `to` stays.
                (Some(_), Some(_)) => vec![gone],
                // The value as the overlay writes it, else as merged.
                (p, None) => vec![
                    gone,
                    Edit {
                        node: node.into(),
                        name: to.clone(),
                        value: p.or_else(|| n.prop(from)).map(|p| p.raw.clone()),
                    },
                ],
            }
        }
    };
    let mut text = Some(text.to_string());
    for e in &edits {
        let n = merged.find_path(&e.node);
        text = text.zip(n).map(|(t, n)| applied(&t, n, e));
    }
    text
}

/// `text` with `e` written into its block for the merged node `n`: the statement replaced or
/// removed, or added before the block's `}`; without a block, in a new override block at the end.
/// New lines end as the text's lines do.
fn applied(text: &str, n: &Node, e: &Edit) -> String {
    let doc = source::parse(text);
    let nodes: Vec<&Node> = doc.walk().filter(|m| same(m, n)).collect();
    let found = nodes.iter().rev().find_map(|m| m.prop(&e.name));
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split('\n').collect();
    // Byte offset of a (row, byte column).
    let at = |(r, c): (usize, usize)| {
        let start: usize = lines.iter().take(r).map(|l| l.len() + 1).sum();
        (start + c).min(text.len())
    };
    let (from, to, new) = match (found, nodes.last()) {
        (Some(p), _) => {
            let (first, last) = (lines[p.row], lines[p.end_row]);
            let (head, tail) = (&first[..p.col], &last[p.end_col..]);
            let to = at((p.end_row, last.len()));
            match &e.value {
                None if (head.to_string() + tail).trim().is_empty() => {
                    (at((p.row, 0)), at((p.end_row + 1, 0)), String::new())
                }
                None => (at((p.row, 0)), to, format!("{head}{tail}")),
                Some(_) => (at((p.row, 0)), to, format!("{head}{}{tail}", e.statement())),
            }
        }
        (None, Some(m)) => {
            // The block's `}`, which may sit on a line before its `;`.
            let end = text[..at((m.end_row, m.end_col))].rfind('}').unwrap_or(0);
            let first = lines[m.row];
            let indent = &first[..first.len() - first.trim_start().len()];
            // The closing line's own indent is already before the `}`.
            (end, end, format!("\t{}{nl}{indent}", e.statement()))
        }
        (None, None) => {
            let head = if n.path == "/" {
                "/".into()
            } else {
                n.reference()
            };
            let gap = match text {
                "" => String::new(),
                t if t.ends_with('\n') => nl.into(),
                _ => nl.repeat(2),
            };
            return format!("{text}{gap}{head} {{{nl}\t{}{nl}}};{nl}", e.statement());
        }
    };
    format!("{}{new}{}", &text[..from], &text[to..])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Statements are found by position: here a label holding the property's name, a value seen
    /// earlier on the line, and a node closed on the line that closes its parents.
    #[test]
    fn one_line_nodes() {
        let node =
            "ureg: serial@1 { compatible = \"st,stm32-uart\"; current-speed = <1>; reg = <1>;";
        let text = format!("/ {{ soc {{ {node} }}; }}; }};\n");
        let doc = source::parse(&text);
        let n = doc.find_path("/soc/serial@1").unwrap();
        let edit = |name: &str, value: &str| Edit {
            node: n.path.clone(),
            name: name.into(),
            value: Some(value.into()),
        };
        let edited = node.replace("reg = <1>", "reg = <2>");
        let new = applied(&text, n, &edit("reg", "<2>"));
        assert_eq!(new, format!("/ {{ soc {{ {edited} }}; }}; }};\n"));
        let new = applied(&text, n, &edit("single-wire", ""));
        let doc = source::parse(&new);
        let serial = doc.find_path("/soc/serial@1").unwrap();
        assert!(serial.prop("single-wire").is_some(), "{new}");
    }

    /// The merged tree of a board whose disabled uart0 has its speed misspelt.
    const MERGED: &str =
        "/ { uart0: serial@1000 { current_speed = <9600>; status = \"disabled\"; }; };\n";

    fn fix(edit: &check::Edit, text: &str) -> Option<String> {
        fixed(&source::parse(MERGED), "/serial@1000", edit, text)
    }

    fn enable(text: &str) -> Option<String> {
        fix(&check::Edit::Enable("/serial@1000".into()), text)
    }

    /// A rename keeps a value the overlay already gives the new name, and once applied it is not
    /// offered again.
    #[test]
    fn renames_once() {
        let rename = check::Edit::Rename {
            from: "current_speed".into(),
            to: "current-speed".into(),
        };
        let once = fix(&rename, "&uart0 {\n\tcurrent_speed = <9600>;\n};\n").unwrap();
        assert_eq!(once, "&uart0 {\n\tcurrent-speed = <9600>;\n};\n");
        assert_eq!(fix(&rename, &once.replace("9600", "115200")), None);
        let both = "&uart0 {\n\tcurrent_speed = <9600>;\n\tcurrent-speed = <115200>;\n};\n";
        let kept = "&uart0 {\n\tcurrent-speed = <115200>;\n};\n";
        assert_eq!(fix(&rename, both).as_deref(), Some(kept));
    }

    /// A block left open while typing gets no fix; the preprocessor's lines and macros in cells
    /// are no syntax error.
    #[test]
    fn open_blocks() {
        assert_eq!(enable("&i2c0 {\n\tclock-frequency = <1>;\n"), None);
        let text = "#include <zephyr/dt-bindings/pinctrl/stm32-pinctrl.h>\n\
                    #define FLAGS (A | B)\n\
                    &uart0 {\n\tpinctrl-0 = <STM32_PINMUX('A', 9, AF7)>;\n\
                    \tclock-frequency = <DT_FREQ_M(8)>;\n\tflags = <(A | B)>;\n};\n";
        let okay = text.replace("};\n", "\tstatus = \"okay\";\n};\n");
        assert_eq!(enable(text), Some(okay));
    }

    /// A new statement goes before the block's `}` when the `;` is on a later line, and new lines
    /// end as the overlay's lines do. A new overlay starts with its block.
    #[test]
    fn insert_places() {
        let split = enable("&uart0 {\n\tfoo;\n}\n;\n");
        assert_eq!(
            split.as_deref(),
            Some("&uart0 {\n\tfoo;\n\tstatus = \"okay\";\n}\n;\n")
        );
        let crlf = enable("&uart0 {\r\n\tfoo;\r\n};\r\n");
        let want = "&uart0 {\r\n\tfoo;\r\n\tstatus = \"okay\";\r\n};\r\n";
        assert_eq!(crlf.as_deref(), Some(want));
        let crlf = enable("/ {\r\n};\r\n");
        let want = "/ {\r\n};\r\n\r\n&uart0 {\r\n\tstatus = \"okay\";\r\n};\r\n";
        assert_eq!(crlf.as_deref(), Some(want));
        let new = enable("");
        assert_eq!(new.as_deref(), Some("&uart0 {\n\tstatus = \"okay\";\n};\n"));
    }
}
