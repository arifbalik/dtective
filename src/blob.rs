//! Devicetree blobs (`.dtb`, `/sys/firmware/fdt`): read into the source model through the text
//! `dtc -I dtb -O dts` prints for them, so values take the types dtc guesses.

use std::collections::HashMap;
use std::fmt::Write;

use anyhow::Context;
use dtoolkit::Property as _;
use dtoolkit::fdt::{Fdt, FdtEvent};
use indexmap::IndexMap;

use crate::source::{self, Doc};

/// A devicetree blob read into the source model.
#[derive(Debug, Default)]
pub struct Blob {
    /// The tree as `dtc -I dtb -O dts` prints it, without the labels dtc makes from `__symbols__`.
    pub text: String,
    /// `text` parsed: no labels and no origins, and phandles in values stay numbers.
    pub doc: Doc,
    /// The path of the node each phandle names, from `phandle` and `linux,phandle`.
    pub phandles: HashMap<u32, String>,
    /// Each label in `/__symbols__` and the path it names, in blob order.
    pub symbols: IndexMap<String, String>,
}

/// Read a flattened devicetree, up to the total size its header gives, so a blob dumped with
/// padding after it reads. A blob that is cut short or whose header, offsets or structure do not
/// hold together is an error, and so is one whose text does not parse, such as a property named
/// `#if`.
pub fn read(bytes: &[u8]) -> anyhow::Result<Blob> {
    let size = bytes
        .get(4..8)
        .map(|s| s.try_into().map(u32::from_be_bytes));
    let bytes = match size {
        Some(Ok(n)) => bytes.get(..n as usize).unwrap_or(bytes),
        _ => bytes,
    };
    let fdt = Fdt::new(bytes).context("not a valid devicetree blob")?;
    let mut blob = Blob::default();
    let out = &mut blob.text;
    out.push_str("/dts-v1/;\n\n");
    for r in fdt.memory_reservations() {
        let _ = writeln!(
            out,
            "/memreserve/\t{:#018x} {:#018x};",
            r.address(),
            r.size()
        );
    }
    // The paths of the open nodes, the root first.
    let mut paths: Vec<String> = Vec::new();
    for event in fdt.events() {
        match event {
            FdtEvent::BeginNode { name, depth, .. } => {
                let path = match paths.last() {
                    Some(p) => format!("{}/{name}", p.trim_end_matches('/')),
                    None => "/".to_string(),
                };
                if depth > 0 {
                    out.push('\n');
                }
                tabs(out, depth);
                out.push_str(if depth == 0 { "/" } else { name });
                out.push_str(" {\n");
                paths.push(path);
            }
            FdtEvent::Property(p) => {
                let path = paths.last().map_or("/", String::as_str);
                let (name, v) = (p.name(), p.value());
                tabs(out, paths.len());
                out.push_str(name);
                value(out, v);
                if let (Ok(cell), "phandle" | "linux,phandle") = (<[u8; 4]>::try_from(v), name) {
                    let ph = u32::from_be_bytes(cell);
                    blob.phandles.entry(ph).or_insert_with(|| path.to_string());
                }
                if path == "/__symbols__" {
                    let target = v.split(|&b| b == 0).next().unwrap_or_default();
                    let target = String::from_utf8_lossy(target).into_owned();
                    blob.symbols.insert(name.to_string(), target);
                }
            }
            FdtEvent::EndNode { depth } => {
                tabs(out, depth);
                out.push_str("};\n");
                paths.pop();
            }
        }
    }
    blob.doc = source::parse(&blob.text);
    if let Some((row, e)) = blob.doc.errors.first() {
        anyhow::bail!(
            "cannot read the devicetree blob's source, line {}: {e}",
            row + 1
        );
    }
    Ok(blob)
}

fn tabs(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n('\t', n));
}

/// ` = <value>;` and a newline, typed as dtc's `guess_value_type` types it: strings when every
/// byte is printable or NUL, the last is NUL and NULs are at most half; else cells when the
/// length is a multiple of four; else bytes. Only `;` for an empty value.
fn value(out: &mut String, v: &[u8]) {
    if v.is_empty() {
        out.push_str(";\n");
        return;
    }
    out.push_str(" =");
    let printable = |b: &u8| matches!(b, 0 | 7..=13 | b' '..=b'~');
    let nuls = v.iter().filter(|&&b| b == 0).count();
    if v.ends_with(&[0]) && v.iter().all(printable) && nuls <= v.len() - nuls {
        for (i, s) in v[..v.len() - 1].split(|&b| b == 0).enumerate() {
            out.push_str(if i == 0 { " \"" } else { ", \"" });
            for &b in s {
                match b {
                    7 => out.push_str("\\a"),
                    8 => out.push_str("\\b"),
                    b'\t' => out.push_str("\\t"),
                    b'\n' => out.push_str("\\n"),
                    11 => out.push_str("\\v"),
                    12 => out.push_str("\\f"),
                    b'\r' => out.push_str("\\r"),
                    b'\\' | b'"' => {
                        out.push('\\');
                        out.push(b.into());
                    }
                    _ => out.push(b.into()),
                }
            }
            out.push('"');
        }
    } else if v.len().is_multiple_of(4) {
        out.push_str(" <");
        for (i, c) in v.as_chunks::<4>().0.iter().enumerate() {
            let sep = if i == 0 { "" } else { " " };
            let _ = write!(out, "{sep}{:#04x}", u32::from_be_bytes(*c));
        }
        out.push('>');
    } else {
        out.push_str(" [");
        for (i, b) in v.iter().enumerate() {
            let sep = if i == 0 { "" } else { " " };
            let _ = write!(out, "{sep}{b:02x}");
        }
        out.push(']');
    }
    out.push_str(";\n");
}

/// The blobs in `tests/fixtures/linux/blob` are built with `dtc -I dts -O dtb` from the sources of
/// the same name in `tests/fixtures` (`zephyr.dtb` with `-@`, `faults.dtb` with `-f`) and from
/// `values.dts` beside them, which holds the values whose type dtc guesses.
#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::*;
    use crate::source::{Cell, Piece, Property};

    const FIXTURES: [&str; 3] = ["zephyr", "conflict", "faults"];

    fn fixture(name: &str) -> Vec<u8> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/blob");
        std::fs::read(dir.join(format!("{name}.dtb"))).unwrap()
    }

    /// The bytes a blob holds for `p` of `doc`: each reference the phandle (in cells) or path
    /// (outside them) of its node in `blob`; `None` for a reference to nothing or an expression.
    fn bytes(p: &Property, doc: &Doc, blob: &Blob) -> Option<Vec<u8>> {
        let path = |r: &str| match r.starts_with('/') {
            true => Some(r.to_string()),
            false => doc.find_label(r).map(|n| n.path.clone()),
        };
        let phandle = |r: &str| {
            let path = path(r)?;
            (blob.phandles.iter()).find_map(|(ph, p)| (*p == path).then_some(u64::from(*ph)))
        };
        let mut out = Vec::new();
        for piece in &p.value {
            match piece {
                Piece::Str(s) => out.extend(s.bytes().chain([0])),
                Piece::Bytes(b) => out.extend(b),
                Piece::Ref(r) => out.extend(path(r)?.bytes().chain([0])),
                Piece::Cells { bits, cells } => {
                    for c in cells {
                        let n = match c {
                            Cell::Num(n) => *n,
                            Cell::Ref(r) => phandle(r)?,
                            Cell::Expr(_) => return None,
                        };
                        out.extend(&n.to_be_bytes()[8 - usize::from(*bits / 8)..]);
                    }
                }
            }
        }
        Some(out)
    }

    #[test]
    fn reads_the_tree_its_source_built() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in FIXTURES {
            let src = std::fs::read_to_string(dir.join(format!("{name}.dts"))).unwrap();
            let src = source::parse(&src);
            let blob = read(&fixture(name)).unwrap();
            assert_eq!(blob.doc.errors, [], "{name}");
            assert!(
                blob.doc
                    .walk()
                    .all(|n| n.labels.is_empty() && n.origin.is_none())
            );
            let paths = |d: &Doc| {
                let paths = d.walk().map(|n| n.path.clone());
                paths
                    .filter(|p| !p.starts_with("/__symbols__"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(paths(&blob.doc), paths(&src), "{name}");
            // Only a reference to a missing node, which dtc -f writes empty, is left unchecked.
            let mut unchecked = Vec::new();
            for (s, b) in src.walk().zip(blob.doc.walk()) {
                let added = |p: &&Property| p.name == "phandle" && s.prop("phandle").is_none();
                let props: Vec<_> = b.props.iter().filter(|p| !added(p)).collect();
                let names =
                    |ps: &[&Property]| ps.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
                assert_eq!(names(&props), names(&s.props.iter().collect::<Vec<_>>()));
                for (sp, bp) in s.props.iter().zip(props) {
                    match bytes(sp, &src, &blob) {
                        Some(v) => assert_eq!(
                            bytes(bp, &blob.doc, &blob),
                            Some(v),
                            "{} {}",
                            s.path,
                            sp.name
                        ),
                        None => unchecked.push(format!("{} {}", s.path, sp.name)),
                    }
                }
            }
            let expected: &[&str] = match name {
                "faults" => &["/chosen zephyr,shell-uart"],
                _ => &[],
            };
            assert_eq!(unchecked, expected, "{name}");
        }
    }

    #[test]
    fn phandles_and_symbols() {
        let blob = read(&fixture("zephyr")).unwrap();
        assert_eq!(blob.symbols["uart4"], "/soc/serial@40010000");
        let soc = blob.doc.find_path("/soc").unwrap();
        let value = &soc.prop("interrupt-parent").unwrap().value;
        let [Piece::Cells { cells, .. }] = &value[..] else {
            panic!("{value:?}")
        };
        let [Cell::Num(gic)] = cells[..] else {
            panic!("{cells:?}")
        };
        assert_eq!(
            blob.phandles[&u32::try_from(gic).unwrap()],
            blob.symbols["gic"]
        );
        assert_eq!(blob.symbols["gic"], "/gic@a0021000");
        assert!(read(&fixture("conflict")).unwrap().symbols.is_empty());
        assert_eq!(read(&fixture("values")).unwrap().phandles[&7], "/n");
    }

    #[test]
    fn guesses_types_as_dtc_does() {
        let text = read(&fixture("values")).unwrap().text;
        let props = [
            "p0;",
            r#"p1 = "okay";"#,
            r#"p2 = "a", "b";"#,
            r#"p3 = "ab", "";"#,
            "p4 = [61 00 00];",
            "p5 = [00];",
            "p6 = <0x01>;",
            r#"p7 = "tab\there \"q\" \\";"#,
            "p8 = [01 02 03];",
            "p9 = [61 00 00 62 00];",
            r#"p10 = "\a\b\v\f\r\n";"#,
            "p11 = [ff 00];",
            "p12 = <0x00 0x05>;",
        ];
        let mut expected =
            "/dts-v1/;\n\n/memreserve/\t0x0000000000001000 0x0000000000002000;\n/ {\n".to_string();
        expected.extend(props.map(|p| format!("\t{p}\n")));
        expected.push_str("\n\tn {\n\t\tlinux,phandle = <0x07>;\n\t};\n};\n");
        assert_eq!(text, expected);
    }

    #[test]
    fn malformed_blobs_are_errors() {
        let good = fixture("faults");
        for n in 0..good.len() {
            assert!(read(&good[..n]).is_err(), "cut at {n}");
            // The same cut with a total size that matches, which reaches the later checks.
            let mut cut = good[..n].to_vec();
            if let Some(size) = cut.get_mut(4..8) {
                size.copy_from_slice(&u32::try_from(n).unwrap().to_be_bytes());
            }
            assert!(read(&cut).is_err(), "cut at {n}, size patched");
        }
        // Flipped bits in the header, and in the first and last byte of each word of the
        // structure block (tokens, lengths, name offsets), may read or fail, never panic.
        let word = |at: usize| u32::from_be_bytes(good[at..at + 4].try_into().unwrap()) as usize;
        let (start, size) = (word(8), word(36));
        let header = (0..40).flat_map(|i| [(i, 0x01), (i, 0x80), (i, 0xff)]);
        let words = (start..start + size).step_by(4);
        for (i, mask) in header.chain(words.flat_map(|i| [(i, 0xff), (i + 3, 0xff)])) {
            let mut bad = good.clone();
            bad[i] ^= mask;
            let _ = read(&bad);
        }
    }

    #[test]
    fn padding_after_the_blob_reads() {
        let good = fixture("values");
        let mut padded = good.clone();
        padded.extend([0; 64]);
        assert_eq!(read(&padded).unwrap().text, read(&good).unwrap().text);
    }

    #[test]
    fn source_that_does_not_parse_is_an_error() {
        // `#if` is a valid property name that the grammar reads as a preprocessor line.
        let mut blob = fixture("values");
        let at = blob.windows(4).position(|w| w == b"p10\0").unwrap();
        blob[at..at + 3].copy_from_slice(b"#if");
        let e = read(&blob).unwrap_err().to_string();
        assert!(e.contains("line 15: syntax error near `#if"), "{e}");
    }

    /// `dtc -I dtb -O dts` on `dtb`, without the labels dtc makes from `__symbols__`.
    fn dtc(dtb: &Path) -> Option<String> {
        let out = Command::new("dtc")
            .args(["-q", "-I", "dtb", "-O", "dts"])
            .arg(dtb)
            .output();
        let text = String::from_utf8(out.ok()?.stdout).unwrap();
        let labels = regex::Regex::new(r"(?m)^(\t*)(?:[\w]+: )+").unwrap();
        Some(labels.replace_all(&text, "$1").into_owned())
    }

    /// The fixtures, and the MP135F-DK dtb when there is a kernel build, read as dtc prints them.
    #[test]
    fn prints_what_dtc_prints() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/linux/blob");
        let fixtures = (FIXTURES.iter().chain(&["values"])).map(|n| dir.join(format!("{n}.dtb")));
        let kernel = linux_build().map(|b| b.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb"));
        for dtb in fixtures.chain(kernel.filter(|d| d.is_file())) {
            let Some(expected) = dtc(&dtb) else {
                eprintln!("skipped: no dtc on PATH");
                return;
            };
            let text = read(&std::fs::read(&dtb).unwrap()).unwrap().text;
            assert_eq!(text, expected, "{}", dtb.display());
        }
    }

    /// The kernel build tests read: `DTECTIVE_LINUX_BUILD`, else `~/Work/linux-build/arm-multi_v7`.
    fn linux_build() -> Option<PathBuf> {
        let set = std::env::var_os("DTECTIVE_LINUX_BUILD").filter(|v| !v.is_empty());
        let home =
            || Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"));
        let dir = set
            .map(PathBuf::from)
            .or_else(home)
            .filter(|d| d.join(".config").is_file());
        if dir.is_none() {
            eprintln!("skipped: no kernel build (set DTECTIVE_LINUX_BUILD)");
        }
        dir
    }

    /// Every dtb of the kernel build reads, and as dtc prints it when dtc is on PATH:
    /// `cargo test --release blob::tests::kernel_dtbs -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads every dtb of a kernel build"]
    fn kernel_dtbs() {
        let Some(build) = linux_build() else { return };
        let (mut took, mut read_ok, mut failed) = (std::time::Duration::ZERO, 0, Vec::new());
        let dtbs = walkdir::WalkDir::new(build.join("arch"))
            .into_iter()
            .flatten();
        for dtb in dtbs.filter(|e| e.path().extension().is_some_and(|x| x == "dtb")) {
            let (path, bytes) = (dtb.path(), std::fs::read(dtb.path()).unwrap());
            let start = std::time::Instant::now();
            let blob = read(&bytes);
            took += start.elapsed();
            match blob {
                Ok(b) if dtc(path).is_some_and(|t| t != b.text) => {
                    failed.push(format!("{}: not as dtc prints it", path.display()));
                }
                Ok(_) => read_ok += 1,
                Err(e) => failed.push(format!("{}: {e:#}", path.display())),
            }
        }
        eprintln!("{read_ok} dtbs read in {took:?}");
        assert_eq!(failed, Vec::<String>::new());
        assert!(read_ok > 0);
    }
}
