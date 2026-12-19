//! The render gallery: every block and screen drawn into one HTML page to scroll
//! through after a change, instead of clicking through the app. The cases are found by walking
//! the trees, so a render that changes shows up here when the gallery is run again:
//!
//! `cargo test gallery::gallery -- --ignored` writes `target/gallery.html`.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::{fs, io};

use crate::tui::config::{Block as B, Config, Filters, NodeView, Palette};
use dtective::check::{Check, Edit, Problem, Severity};
use dtective::explain::{self, Context};
use dtective::project::Project;
use dtective::report;
use dtective::source::{self, Doc, Node};
use dtective::usage::{How, Use};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode as K, KeyModifiers as M};
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};

use super::export::{self, BG, FG, esc};
use super::tests::{FIXTURE, area, draw, in_workspace, key, press, settle, uart4};
use super::text::{self, Ink};
use super::{App, Popup};

// Builds and trees in the workspace (see `in_workspace`).
const BUILD: &str = "zephyr/build";
const ZEPHYR: &str = "zephyr";
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
/// The RT1170 EVK shell sample built with every driver class on; read only.
const BIG: &str = "big/mimxrt1170_evk-all";
const TARGET: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/target");
/// The nRF54H20 DK built with every driver class on, whose nodes are written by many files.
const NRF: &str = "big/nrf54h20dk-all";
/// The STM32U083 DK TSC keys test.
const TSC: &str = "tsc";
/// The NUCLEO-L476RG shell sample of the wide test, with two pin conflicts.
const NUCLEO: &str = "wide/builds/shell/nucleo_l476rg_stm32l476xx/zephyr_gnu/samples/\
                      subsys/shell/shell_module/sample.shell.shell_module";
/// The SAM E70 Xplained shell sample of the wide test, Atmel pins by port letter.
const SAM: &str = "wide/builds/shell/sam_e70_xplained_same70q21b/zephyr_gnu/samples/\
                   subsys/shell/shell_module/sample.shell.shell_module";
/// hello_world on the nRF9160 DK from the wide test, with two nodes of board-local bindings.
const LOCAL: &str = "wide/builds/hello/nrf9160dk@0.14.0_nrf9160/zephyr_gnu/\
                     samples/hello_world/sample.basic.helloworld";

/// A caption and the drawing, or why there is none.
type Tile = (String, Result<Buffer, String>);

/// Sections of tiles, each under its name.
#[derive(Default)]
struct Gallery(Vec<(String, Vec<Tile>)>);

impl Gallery {
    fn section(&mut self, name: &str) {
        self.0.push((name.into(), Vec::new()));
    }

    fn tile(&mut self, caption: String, buf: Buffer) {
        self.0.last_mut().unwrap().1.push((caption, Ok(buf)));
    }

    /// A case that could not be drawn, and why.
    fn note(&mut self, caption: String, why: impl Into<String>) {
        self.0
            .last_mut()
            .unwrap()
            .1
            .push((caption, Err(why.into())));
    }

    fn html(&self) -> String {
        let name = dtective::NAME;
        let mut s = HEAD.replace("<title>", &format!("<title>{name} "));
        s += &format!("<nav><h1>{name} render gallery</h1>");
        for (i, (name, tiles)) in self.0.iter().enumerate() {
            let _ = write!(
                s,
                "<details><summary><a href=\"#s{i}\">{}</a> ({})</summary>",
                esc(name),
                tiles.len()
            );
            for (j, (c, _)) in tiles.iter().enumerate() {
                let _ = write!(s, "<a href=\"#s{i}-{j}\">{}</a><br>", esc(c));
            }
            s += "</details>";
        }
        s += "</nav>";
        for (i, (name, tiles)) in self.0.iter().enumerate() {
            let _ = write!(s, "<h2 id=\"s{i}\">{}</h2>", esc(name));
            for (j, (c, t)) in tiles.iter().enumerate() {
                let body = match t {
                    Ok(b) => format!("<pre>{}</pre>", export::pre(&export::screen(b))),
                    Err(why) => format!("<p class=\"note\">{}</p>", esc(why)),
                };
                let _ = write!(
                    s,
                    "<figure id=\"s{i}-{j}\"><figcaption>{}</figcaption>{body}</figure>",
                    esc(c)
                );
            }
        }
        s + "</body></html>\n"
    }
}

const HEAD: &str = "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
<title>render gallery</title><style>\
body{background:#101014;color:#ccc;font:14px sans-serif;margin:0 1em 4em}\
nav{columns:20em}nav details{break-inside:avoid}nav a{color:#8ab4f8;font-size:12px}\
h2{border-top:1px solid #333;padding-top:.5em;margin-top:2em}\
figure{display:inline-block;vertical-align:top;margin:.6em}\
figcaption{font-size:12px;color:#9aa;margin-bottom:2px}\
pre{background:#1a1b26;color:#c0caf5;margin:0;line-height:1.15;\
font:13px/1.15 'JetBrainsMono Nerd Font','JetBrains Mono','DejaVu Sans Mono',monospace}\
.note{color:#e0af68}</style></head><body>";

/// Block `b` drawn alone `w` wide, as tall as its text.
fn block(app: &mut App, b: B, w: u16) -> Buffer {
    let mut render = |h| {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw_block(f, b, f.area())).unwrap();
        t.backend().buffer().clone()
    };
    let tall = render(300);
    let used = (1..299)
        .rev()
        .find(|&y| (1..w - 1).any(|x| tall[(x, y)].symbol() != " "));
    render(used.map_or(3, |y| y + 2))
}

/// Block `b` drawn alone, `w` by `h`.
fn sized(app: &mut App, b: B, w: u16, h: u16) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw_block(f, b, f.area())).unwrap();
    t.backend().buffer().clone()
}

/// The part of `buf` in `r`.
fn crop(buf: &Buffer, r: Rect) -> Buffer {
    let mut out = Buffer::empty(Rect::new(0, 0, r.width, r.height));
    for p in r.positions() {
        out[(p.x - r.x, p.y - r.y)] = buf[p].clone();
    }
    out
}

/// A label, else a path.
fn find<'a>(doc: &'a Doc, key: &str) -> Option<&'a Node> {
    match key.starts_with('/') {
        true => doc.find_path(key),
        false => doc.find_label(key),
    }
}

/// The text cursor on `key`'s `prop` (else on the node's line), the node selected.
fn cursor(app: &mut App, key: &str, prop: Option<&str>) -> Option<String> {
    let n = find(&app.p.merged, key)?;
    let row = match prop {
        Some(p) => n.prop(p)?.row,
        None => n.row,
    };
    let path = n.path.clone();
    app.focus = B::Sources;
    app.goto_row(row);
    Some(path)
}

/// The build in `dir` with its Kconfig and usage scans done.
pub(super) fn scanned(dir: &str) -> Option<App> {
    let dir = &in_workspace(dir);
    if !Path::new(dir).join("zephyr/.config").exists() {
        return None;
    }
    let mut app = App::open(Path::new(dir), None, Config::default()).ok()?;
    let k = app.kloading.take()?.join().ok()?;
    app.p.kconfig = Some(k.map_err(|e| format!("{e:#}")));
    let i = app.loading.take()?.join().ok()?;
    app.p.index = Some(i.map_err(|e| format!("{e:#}")));
    settle(&mut app);
    Some(app)
}

/// The Sources block of node `key` of the build in `dir` with the cursor on each of `props`, wide
/// and narrow, with the API macros under it.
fn api_tiles(g: &mut Gallery, app: &mut App, dir: &str, key: &str, props: &[&str]) {
    for prop in props {
        for (w, h) in [(160, 45), (80, 40)] {
            cursor(app, key, Some(prop));
            let rule = app.txt.at.iter().rposition(|a| a.rule);
            app.txt.top = rule.unwrap_or(0);
            // The cursor and the rows under it in view, as moving onto it leaves them.
            draw(app, w, h);
            press(app, K::Down);
            press(app, K::Up);
            let what = format!("{key} ({dir}) · API macros · cursor on {prop}");
            let buf = draw(app, w, h);
            g.tile(
                format!("{what} · {w}x{h}"),
                crop(&buf, area(app, B::Sources)),
            );
        }
    }
}

/// Info block `b` for each `(case, key, prop)`, `w` wide.
fn info(g: &mut Gallery, app: &mut App, b: B, cases: &[(&str, String, Option<&str>)], w: u16) {
    for (case, key, prop) in cases {
        let what = format!("{b:?} · {key} · {} · {case}", prop.unwrap_or("-"));
        match cursor(app, key, *prop) {
            Some(path) => g.tile(
                what.replace(&format!(" {key} "), &format!(" {path} ")),
                block(app, b, w),
            ),
            None => g.note(what, "no such node or property in this tree"),
        }
    }
}

/// The Kconfig and Context blocks of a kernel build's nodes, `w` wide, once the whole tree is
/// searched for each, and the whole screen: the MP135F-DK dtb of `DTECTIVE_LINUX_BUILD`, else of
/// `~/Work/linux-build/arm-multi_v7`.
fn kernel(g: &mut Gallery, w: u16) {
    let dir = dtective::kernel::linux_build();
    let dtb = dir.map(|d| d.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb"));
    let app = dtb
        .filter(|d| d.is_file())
        .and_then(|d| App::open(&d, None, Config::default()).ok());
    let Some(mut app) = app else {
        return g.note(
            "kernel build".into(),
            "no kernel build with stm32mp135f-dk.dtb",
        );
    };
    settle(&mut app);
    let searching = |app: &App| {
        let n = app.selected();
        n.is_some_and(|n| {
            app.context_report(n)
                .notes
                .iter()
                .any(|n| n.text.starts_with("searching"))
        })
    };
    let cases = [
        ("built in, a fallback and a text match", "ethernet1"),
        ("module", "dcmipp"),
        ("okay node, symbol not set", "goodix"),
        ("not built: a menu it sits in is off", "m_can1"),
        ("no driver", "crc1"),
        ("AMBA device, by its peripheral id", "sdmmc1"),
        (
            "AMBA device without a peripheral id",
            "/soc/bus@50080000/etm@500dc000",
        ),
        ("no compatible", "/chosen"),
    ];
    for (case, key) in cases {
        cursor(&mut app, key, None);
        let start = Instant::now();
        while searching(&app) && start.elapsed() < std::time::Duration::from_secs(60) {
            app.landed();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for b in [B::Kconfig, B::Context] {
            info(g, &mut app, b, &[(case, key.into(), None)], w);
        }
    }
    cursor(&mut app, "ethernet1", None);
    g.tile(
        "whole screen · ethernet1 · 220x55".into(),
        draw(&mut app, 220, 55),
    );
    // Problems as the build has it, then with the messages dt-validate gives on this tree.
    app.problems.open = true;
    g.tile(
        "Problems · as the build has it".into(),
        draw(&mut app, 150, 42),
    );
    let lines =
        "stm32mp135f-dk.dtb: adc@48004000 (st,stm32mp13-adc-core): adc@0:interrupts: 0 was expected
\tfrom schema $id: http://devicetree.org/schemas/iio/adc/st,stm32-adc.yaml
stm32mp135f-dk.dtb: adc@48003000 (st,stm32mp13-adc-core): adc@0:interrupts: 0 was expected
\tfrom schema $id: http://devicetree.org/schemas/iio/adc/st,stm32-adc.yaml
";
    let source = app.p.root.clone().unwrap_or_default();
    let found = dtective::schema::problems(&app.p.merged, &dtective::schema::parse(lines), &source);
    app.p.take(dtective::project::Done::Schema(Ok(found)));
    app.refresh();
    g.tile(
        "Problems · dt-validate's messages (injected)".into(),
        draw(&mut app, 150, 42),
    );
}

/// Each Nodes view `w` by `h`, the tree also with each filter on and Kind and Board with okay
/// only, node `key` selected before each, then Board with its first pin picked and its users in
/// Context: the whole screen, or the Nodes block alone.
fn node_views(g: &mut Gallery, app: &mut App, key: &str, w: u16, h: u16, whole: bool) {
    use NodeView::*;
    let f = |okay, devices, problems| Filters {
        okay,
        devices,
        problems,
    };
    let none = f(false, false, false);
    let views = [
        (Tree, none),
        (Tree, f(true, false, false)),
        (Tree, f(false, true, false)),
        (Tree, f(false, false, true)),
        (Kind, none),
        (Kind, f(true, false, false)),
        (Board, none),
        (Board, f(true, false, false)),
        (Board, none),
    ];
    for (i, (v, on)) in views.into_iter().enumerate() {
        cursor(app, key, None);
        app.focus = B::Nodes;
        app.nodes.filters = on;
        app.set_view(v);
        let title = app.nodes_title();
        let mut name = format!("Nodes · {v:?}{}", title.trim().trim_start_matches("Nodes"));
        if i == views.len() - 1 {
            pick_pin(app, w, h);
            name = format!("{name} · a pin picked");
        }
        let buf = draw(app, w, h);
        let buf = if whole {
            buf
        } else {
            crop(&buf, area(app, B::Nodes))
        };
        g.tile(format!("{name} · {w}x{h}"), buf);
    }
    app.nodes.filters = Filters::default();
    app.set_view(Tree);
}

/// In the Board view, every row open and the first pin row picked, its users in Context.
pub(super) fn pick_pin(app: &mut App, w: u16, h: u16) {
    app.focus = B::Nodes;
    draw(app, w, h);
    app.fold_outline(true);
    draw(app, w, h);
    press(app, K::Home);
    for _ in 0..200 {
        if app.on_pin() {
            break;
        }
        press(app, K::Down);
        draw(app, w, h);
    }
    app.focus = B::Nodes;
}

/// The first node below the root (as its path) that `f` holds for.
fn first(app: &App, f: impl Fn(&App, &Node) -> bool) -> Option<String> {
    app.p
        .merged
        .walk()
        .find(|n| n.path != "/" && f(app, n))
        .map(|n| n.path.clone())
}

/// Files on the STM32MP135F-DK tree of the kernel build `DTECTIVE_LINUX_BUILD`, else
/// `~/Work/linux-build/arm-multi_v7`: the kernel schemas.
fn kernel_files(g: &mut Gallery, w: u16) {
    g.section("Files · MP135 kernel build (stm32mp135f-dk.dtb)");
    let build = std::env::var_os("DTECTIVE_LINUX_BUILD").filter(|v| !v.is_empty());
    let home =
        || Some(PathBuf::from(std::env::var_os("HOME")?).join("Work/linux-build/arm-multi_v7"));
    let dtb = build.map(PathBuf::from).or_else(home).unwrap_or_default();
    let dtb = dtb.join("arch/arm/boot/dts/st/stm32mp135f-dk.dtb");
    let Ok(mut app) = App::open(&dtb, None, Config::default()) else {
        return g.note(
            "Files · MP135 kernel build".into(),
            format!("no {}", dtb.display()),
        );
    };
    settle(&mut app);
    let cases = [
        ("one include", "ethernet1".into(), None),
        ("two includes", "sdmmc1".into(), None),
        ("no include", "dcmipp".into(), None),
        ("cursor on a property", "ethernet1".into(), Some("snps,pbl")),
        ("no binding: simple-bus", "/soc".into(), None),
        ("no binding: no compatible", "/chosen".into(), None),
        ("no binding found", "/options/u-boot".into(), None),
        ("root", "/".into(), Some("model")),
    ];
    info(g, &mut app, B::Files, &cases, w);
}

#[test]
#[ignore = "writes target/gallery.html; run with `cargo test gallery::gallery -- --ignored`"]
fn gallery() {
    let start = Instant::now();
    let mut g = Gallery::default();
    let mut fixture = uart4();
    draw(&mut fixture, 160, 45);
    let w = area(&fixture, B::Files).width;
    let mut real = scanned(BUILD);
    let build = || format!("no build at {BUILD}");

    // 1. Files: the binding and the files that build the node, on the real build.
    g.section("Files · MP135 build (zephyr.dts.pre)");
    match &mut real {
        Some(app) => {
            let cases = [
                ("value set twice", "uart4".into(), Some("current-speed")),
                (
                    "status: disabled in the SoC file, okay on the board",
                    "uart4".into(),
                    Some("status"),
                ),
                ("cursor on the node's line", "uart4".into(), None),
                ("disabled node", "uart7".into(), Some("status")),
                ("clock controller", "rcc".into(), Some("#clock-cells")),
                ("pin node", "uart4_tx_pd6".into(), Some("pinmux")),
                ("child-binding", "/gpio_keys/button".into(), Some("gpios")),
                ("no binding: no compatible", "/chosen".into(), None),
                ("no binding: simple-bus", "/soc".into(), None),
                ("root", "/".into(), Some("model")),
            ];
            info(&mut g, app, B::Files, &cases, w);
            let narrow = [("40 wide", "uart4".into(), Some("current-speed"))];
            info(&mut g, app, B::Files, &narrow, 40);
        }
        None => g.note("Files · MP135 build".into(), build()),
    }
    g.section("Files · a misspelt property in the overlay (temporary copy of the fixture)");
    let dir = PathBuf::from(TARGET).join("gallery-overlay");
    match super::tests::overlaid(&dir) {
        Some(mut app) => {
            draw(&mut app, 150, 42);
            g.tile(
                "Files · cursor on current_speed".into(),
                block(&mut app, B::Files, w),
            );
            app.focus = B::Files;
            press(&mut app, K::Down);
            g.tile(
                "Files · focused, the first include picked".into(),
                sized(&mut app, B::Files, w, 12),
            );
            (0..20).for_each(|_| press(&mut app, K::Down));
            g.tile(
                "Files · focused, the overlay's row picked".into(),
                sized(&mut app, B::Files, w, 12),
            );
            app.focus = B::Sources;
            g.tile("whole screen · 150x42".into(), draw(&mut app, 150, 42));
        }
        None => g.note(
            "Files · overlay".into(),
            format!("no Zephyr tree at {ZEPHYR}"),
        ),
    }
    g.section("Files · a file opened alone: the file is the one layer");
    let cases = [("zephyr.dts alone", "uart4".into(), Some("current-speed"))];
    info(&mut g, &mut fixture, B::Files, &cases, w);
    let mut cfg = Config::default();
    cfg.zephyr.base = Some(in_workspace(ZEPHYR).into());
    let faults = format!("{FIXTURES}/faults.dts");
    let mut faults = App::open(Path::new(&faults), None, cfg).unwrap();
    let cases = [
        ("faults.dts, a bad value", "uart4".into(), Some("parity")),
        ("faults.dts, required missing", "usart1".into(), None),
    ];
    info(&mut g, &mut faults, B::Files, &cases, w);
    kernel_files(&mut g, w);
    g.section("Files · nRF54H20 (big/nrf54h20dk-all)");
    match scanned(&dtective::build_dir(NRF)) {
        Some(mut app) => {
            let cases = [
                ("uart", "uart136".into(), Some("current-speed")),
                ("cpu", "/cpus/cpu@2".into(), None),
                ("root", "/".into(), Some("compatible")),
            ];
            info(&mut g, &mut app, B::Files, &cases, w);
        }
        None => g.note("Files · nRF54H20".into(), format!("no build at {NRF}")),
    }

    // 3. Kconfig and 4. Context, on the real build.
    g.section("Kconfig");
    match &mut real {
        Some(app) => {
            let report = |f: fn(&dtective::kconfig::Link) -> bool| {
                move |app: &App, n: &Node| match &app.p.kconfig {
                    Some(Ok(i)) => i.report(&app.p.merged, n).links.iter().any(f),
                    _ => false,
                }
            };
            let fixed = first(app, |_, n| n.compatibles().any(|c| c == "fixed-clock"));
            let cases = [
                ("driver on", Some("uart4".into())),
                ("disabled node", Some("uart7".into())),
                (
                    "driver off, VIDEO_DRIVERS not set (mipid02)",
                    Some("mipid02".into()),
                ),
                (
                    "no okay node",
                    first(app, report(|l| l.generated && !l.enabled)),
                ),
                ("no binding", first(app, report(|l| !l.generated))),
                ("driverless compatible (mmio-sram)", Some("sysram".into())),
                ("generic compatible (fixed-clock)", fixed),
                (
                    "driver in an `if` block that is off (spi5, SPI not set)",
                    Some("spi5".into()),
                ),
                ("pin configuration", Some("uart4_tx_pd6".into())),
                ("gpio-keys", Some("/gpio_keys".into())),
                ("gpio-leds child", Some("/leds/led_1".into())),
                ("connector", Some("raspberrypi_header".into())),
                ("root", Some("/".into())),
                ("no compatible", Some("/chosen".into())),
            ];
            for (case, key) in cases {
                match key {
                    Some(k) => info(&mut g, app, B::Kconfig, &[(case, k, None)], w),
                    None => g.note(format!("Kconfig · {case}"), "no such node in the build"),
                }
            }
            // `?` in the block: the full entries.
            cursor(app, "mipid02", None);
            app.focus = B::Kconfig;
            press(app, K::Char('?'));
            g.tile("Kconfig · ? on mipid02".into(), draw(app, 160, 45));
            press(app, K::Esc);
        }
        None => g.note("Kconfig · real build".into(), build()),
    }
    for (dir, case, key) in [
        (NRF, "nRF54H20, per-instance options", "uart136"),
        (NRF, "nRF54H20, disabled instance", "uart135"),
        (TSC, "STM32U083 TSC", "tsc"),
        (
            TSC,
            "disabled node, driver not built (spi1, SPI not set)",
            "spi1",
        ),
        (
            TSC,
            "okay node, driver not built (spi3, SPI not set)",
            "spi3",
        ),
    ] {
        match scanned(&dtective::build_dir(dir)) {
            Some(mut app) => info(&mut g, &mut app, B::Kconfig, &[(case, key.into(), None)], w),
            None => g.note(format!("Kconfig · {case}"), format!("no build at {dir}")),
        }
    }
    g.section("Context");
    match &mut real {
        Some(app) => {
            let graph = |u: &Use| matches!(u.how, How::Requires(_) | How::RequiredBy(_));
            let nothing = first(app, |app, n| {
                n.compatibles().next().is_some() && app.p.uses_of(n).iter().all(graph)
            });
            let mut cases: Vec<(&str, String, Option<&str>)> = vec![
                ("driver and references", "uart4".into(), None),
                ("disabled node", "uart7".into(), None),
                ("memory", "sysram".into(), None),
                ("clock controller", "rcc".into(), None),
                ("pin configuration", "uart4_tx_pd6".into(), None),
                ("gpio-keys child", "/gpio_keys/button".into(), None),
                ("connector", "raspberrypi_header".into(), None),
                ("/chosen", "/chosen".into(), None),
                ("/aliases", "/aliases".into(), None),
                ("root", "/".into(), None),
            ];
            cases.extend(nothing.map(|p| ("only devicetree dependencies", p, None)));
            info(&mut g, app, B::Context, &cases, w);
            // No real build has a device that cannot be ready, so this one is made up.
            let n = app.p.checks.len();
            let ready = injected(app).into_iter().filter(|p| p.kind == Check::Boot);
            app.p.checks.extend(ready);
            let case = ("not ready at boot (injected)", "uart4".into(), None);
            info(&mut g, app, B::Context, &[case], w);
            app.p.checks.truncate(n);
        }
        None => g.note("Context · real build".into(), build()),
    }
    // A file word shows as a link while the mouse pointer is on it.
    if let Some(mut app) = scanned(&dtective::build_dir(TSC)) {
        cursor(&mut app, "tsc", None);
        draw(&mut app, 200, 60);
        let at = area(&app, B::Context);
        let file = (app.links.iter()).find(|(r, t)| {
            at.contains(r.as_position()) && matches!(t, super::link::Target::File(..))
        });
        app.pointer = file.map(|f| f.0.as_position());
        let buf = draw(&mut app, 200, 60);
        g.tile(
            "Context · tsc · the pointer on a file word".into(),
            crop(&buf, at),
        );
    }
    g.section("Context · build tooling: CMake, linker script, flash runner, tests, other images");
    let builds = [
        (
            "tsc",
            vec![
                ("chosen zephyr,sram", "sram0"),
                ("chosen zephyr,flash", "flash0"),
                ("test filter", "tsc"),
                ("code partition, not mapped", "slot0_partition"),
            ],
        ),
        (
            "sysbuild",
            vec![
                ("mapped code partition, sysbuild", "slot0_partition"),
                ("MCUboot's partition", "boot_partition"),
            ],
        ),
        (
            "big/mimxrt1170_evk-all",
            vec![("chosen zephyr,itcm", "itcm")],
        ),
        ("big/nrf54h20dk-all", vec![("shell-uart filter", "uart136")]),
    ];
    for (dir, cases) in builds {
        let Some(mut app) = scanned(&dtective::build_dir(dir)) else {
            g.note(format!("Context · {dir}"), format!("no build at {dir}"));
            continue;
        };
        let cases: Vec<(&str, String, Option<&str>)> = (cases.into_iter())
            .map(|(c, k)| (c, k.to_string(), None))
            .collect();
        info(&mut g, &mut app, B::Context, &cases, w);
    }
    // Without a build only the references between nodes are known.
    let cases = [
        (
            "file opened alone, a node nothing refers to",
            "/cpus".into(),
            None,
        ),
        ("file opened alone, referenced node", "uart4".into(), None),
    ];
    info(&mut g, &mut fixture, B::Context, &cases, w);
    info(
        &mut g,
        &mut fixture,
        B::Kconfig,
        &[("file opened alone", "uart4".into(), None)],
        w,
    );

    g.section("Kconfig and Context · kernel build (stm32mp135f-dk.dtb)");
    kernel(&mut g, w);

    // 5. Problems panel and the build error popup.
    g.section("Problems");
    problems(&mut g);
    g.section("Problems · a kernel log (dmesg fixture board and boot.log)");
    kernel_log(&mut g);

    // 6. The Sources block and the layout.
    g.section("Sources block: the selected node in each file that writes it, then merged");
    let text = |app: &mut App, h: u16| crop(&draw(app, 160, h), area(app, B::Sources));
    // From the top, the cursor where `cursor` put it.
    let top = |app: &mut App, key: &str, prop: Option<&str>, h: u16| {
        cursor(app, key, prop);
        app.txt.top = 0;
        text(app, h)
    };
    match super::tests::tsc() {
        Some(mut app) => {
            let what = "tsc (tsc): three files, then merged · cursor on st,max-count-value";
            g.tile(
                what.into(),
                top(&mut app, "tsc", Some("st,max-count-value"), 75),
            );
            let cases = [("three files", "tsc".into(), Some("st,max-count-value"))];
            info(&mut g, &mut app, B::Files, &cases, w);
        }
        None => g.note("Sources · tsc".into(), "no build at tsc"),
    }
    match &mut real {
        Some(app) => {
            let cases = [
                ("uart4 · cursor on status", "uart4", Some("status")),
                ("/ · children one line each", "/", Some("model")),
                ("/soc · many children", "/soc", None),
            ];
            for (what, key, prop) in cases {
                g.tile(format!("MP135 build · {what}"), top(app, key, prop, 60));
            }
        }
        None => g.note("Sources · MP135 build".into(), build()),
    }
    // The API names over the merged node and the API macros of the cursor's property; a long
    // property's as a table.
    let props = [
        "current-speed",
        "clocks",
        "reg",
        "interrupts",
        "pinctrl-0",
        "status",
    ];
    match scanned(&dtective::build_dir(TSC)) {
        Some(mut app) => api_tiles(&mut g, &mut app, "tsc", "usart2", &props),
        None => g.note("Sources · API macros".into(), "no build at tsc"),
    }
    match scanned(&dtective::build_dir(BIG)) {
        Some(mut app) => {
            api_tiles(&mut g, &mut app, BIG, "arduino_header", &["gpio-map"]);
            api_tiles(&mut g, &mut app, BIG, "mipi_csi2rx", &["clocks"]);
        }
        None => g.note("Sources · API tables".into(), "no build at big"),
    }
    let mut app = uart4();
    g.tile(
        "file opened alone: one block, no merged section · cursor on current-speed".into(),
        top(&mut app, "uart4", Some("current-speed"), 45),
    );
    let mut cfg = Config::default();
    cfg.zephyr.base = Some(in_workspace(ZEPHYR).into());
    let mut faults = App::open(Path::new(&format!("{FIXTURES}/faults.dts")), None, cfg).unwrap();
    settle(&mut faults);
    cursor(&mut faults, "uart4", Some("parity"));
    g.tile(
        "faults.dts · ✗ and ▲ in the gutter, the cursor's problem in the status line".into(),
        draw(&mut faults, 160, 45),
    );
    let (mut app, what) = match real.take() {
        Some(app) => (app, "real build"),
        None => (uart4(), "fixture"),
    };
    cursor(&mut app, "uart4", Some("current-speed"));
    g.section(&format!("Layout ({what}, uart4 current-speed)"));
    for (w, h) in [(220, 60), (160, 45), (120, 40), (100, 40)] {
        g.tile(format!("{w}x{h}"), draw(&mut app, w, h));
    }
    app.focus = B::Context;
    g.tile("100x40 · Context focused".into(), draw(&mut app, 100, 40));
    app.focus = B::Nodes;

    g.section(&format!("Nodes views ({what}, uart4)"));
    node_views(&mut g, &mut app, "uart4", 160, 45, true);
    node_views(&mut g, &mut app, "uart4", 120, 40, false);
    node_views(&mut g, &mut app, "uart4", 80, 30, false);

    g.section(&format!("Keys ({what}): command palette, help, footer"));
    for (w, h) in [(160, 45), (120, 40), (80, 30)] {
        let buf = draw(&mut app, w, h);
        let foot = Rect::new(0, h - 2, w, 2);
        g.tile(format!("status and footer · {w} columns"), crop(&buf, foot));
    }
    key(&mut app, K::Char('p'), M::CONTROL);
    g.tile("palette · empty query".into(), draw(&mut app, 160, 45));
    "men".chars().for_each(|c| press(&mut app, K::Char(c)));
    g.tile("palette · men".into(), draw(&mut app, 160, 45));
    press(&mut app, K::Esc);
    press(&mut app, K::Char(':'));
    "uart".chars().for_each(|c| press(&mut app, K::Char(c)));
    press(&mut app, K::Down);
    g.tile(
        "palette · uart, second row picked".into(),
        draw(&mut app, 120, 40),
    );
    press(&mut app, K::Esc);
    key(&mut app, K::Char('p'), M::CONTROL);
    "problems".chars().for_each(|c| press(&mut app, K::Char(c)));
    g.tile(
        "palette · Problems previewed behind it".into(),
        draw(&mut app, 160, 45),
    );
    press(&mut app, K::Esc);
    key(&mut app, K::Char('p'), M::CONTROL);
    "uart7".chars().for_each(|c| press(&mut app, K::Char(c)));
    g.tile(
        "palette · node uart7 previewed behind it".into(),
        draw(&mut app, 160, 45),
    );
    press(&mut app, K::Esc);
    press(&mut app, K::Char('?'));
    g.tile("? help · 160x45".into(), draw(&mut app, 160, 45));
    g.tile("? help · 120x40".into(), draw(&mut app, 120, 40));
    g.tile("? help · 80x30, one column".into(), draw(&mut app, 80, 30));
    press(&mut app, K::Esc);

    g.section(&format!(
        "Colour palettes ({what}), each from Next colour palette"
    ));
    for _ in Palette::ALL {
        app.next_palette();
        let name = app.cfg.colors.palette.name();
        g.tile(format!("palette {name} · 160x45"), draw(&mut app, 160, 45));
    }

    // 7. The biggest Zephyr tree.
    rt1170(&mut g);
    board_local(&mut g);

    // 8. The pin grid of boards with conflicts and with many ports.
    pin_grids(&mut g);
    live(&mut g);

    let out = PathBuf::from(TARGET).join("gallery.html");
    fs::write(&out, g.html()).unwrap();
    let n: usize = g.0.iter().map(|s| s.1.len()).sum();
    let _ = writeln!(
        io::stderr(),
        "gallery: {n} tiles in {:.1?}: {}",
        start.elapsed(),
        out.display()
    );
}

/// A live tree, the board fixture as `ssh:root@board` shows it: the screen, and Context in each
/// state, with debugfs and without.
fn live(g: &mut Gallery) {
    g.section("Live tree · the board fixture over ssh");
    for debugfs in [true, false] {
        let mut app = super::live::tests::board(debugfs);
        let what = if debugfs {
            "debugfs read"
        } else {
            "no debugfs"
        };
        g.tile(format!("screen · {what} · 150x41"), draw(&mut app, 150, 41));
        let cases: Vec<(&str, String, Option<&str>)> = vec![
            ("bound", "/soc/serial@1000".into(), None),
            ("deferred or unknown", "/soc/i2c@2000/touch@5d".into(), None),
            ("device, no driver", "/soc/crc@3000".into(), None),
            ("no device", "/soc/connector".into(), None),
            ("disabled", "/soc/spi@4000".into(), None),
        ];
        info(g, &mut app, B::Context, &cases, 73);
    }
    let mut app = super::live::tests::board(true);
    info(
        g,
        &mut app,
        B::Kconfig,
        &[("no --build", "/soc/serial@1000".into(), None)],
        73,
    );

    g.section("Live pins · the pins fixture over ssh");
    for (debugfs, pins) in [
        (true, &["PA9", "PA13", "PD0", "PD3"][..]),
        (false, &["PD0"]),
    ] {
        let mut app = super::live::tests::pins(debugfs);
        let what = if debugfs {
            "debugfs read"
        } else {
            "no debugfs"
        };
        for pin in pins {
            super::live::tests::pick(&mut app, pin);
            g.tile(
                format!("Board view · {pin} · {what} · 220x55"),
                draw(&mut app, 220, 55),
            );
        }
        // `dtective pins ssh:board` as plain text.
        let rows = report::pins(&app.p, &|_| true);
        let out = text::pins(Ink::default(), &app.p, &rows);
        let mut buf = Buffer::empty(ratatui::layout::Rect::new(
            0,
            0,
            150,
            out.lines().count() as u16,
        ));
        for (y, l) in out.lines().enumerate() {
            buf.set_string(0, y as u16, l, ratatui::style::Style::new());
        }
        g.tile(format!("pins ssh:board · {what}"), buf);
    }
}

/// The terminal size of the GIF and the screenshots of whole screens: small enough that the text
/// stays readable at the README's width, wide enough that few lines are cut.
const SCREEN: (u16, u16) = (150, 46);

/// Font size, line height and padding of a media page, in pixels; JetBrains Mono is 0.6 em wide.
const FONT: (f32, u16, u16) = (14.0, 17, 12);

/// The pages that `docs/media/make.sh` photographs, each named with its size in pixels, and the
/// GIF's frames with how long each shows.
struct Media {
    pages: String,
    hero: String,
    /// The build directory's name, which the title line shows as `build`.
    dir: String,
}

impl Media {
    fn new(dir: &str) -> Self {
        let dir = dir.to_string();
        let out = PathBuf::from(TARGET).join("media");
        let _ = fs::remove_dir_all(&out);
        fs::create_dir_all(&out).unwrap();
        Self {
            pages: String::new(),
            hero: String::new(),
            dir,
        }
    }

    /// `buf` as a page of its own, with the build directory's name in the title made neutral.
    fn page(&mut self, name: &str, buf: &Buffer) {
        self.marked(name, buf, &[]);
    }

    /// `buf` as a page with numbered badges over it, each at a cell of `marks`.
    fn marked(&mut self, name: &str, buf: &Buffer, marks: &[(u16, u16)]) {
        let mut buf = buf.clone();
        retitle(&mut buf, &self.dir, "build");
        let (fs, lh, pad) = FONT;
        let cell = |c: u16| f32::from(c) * fs * 0.6 + f32::from(pad);
        let mut body = export::pre(&export::screen(&buf));
        for (i, &(x, y)) in marks.iter().enumerate() {
            let _ = write!(
                body,
                "<b style=\"position:absolute;left:{:.0}px;top:{}px\">{}</b>",
                cell(x) - 4.0,
                y * lh + pad - 3,
                i + 1
            );
        }
        self.write(name, buf.area.width, buf.area.height, &body);
    }

    /// A command line example: the parts of the text that `out` prints, which `keep` gives as
    /// first and end lines of the plain text, `...` after each part that stops short, in the
    /// colours `--color always` prints it in.
    fn command(&mut self, name: &str, out: &dyn Fn(Ink) -> String, keep: &[(usize, usize)]) {
        let cut = |text: String| {
            let lines: Vec<&str> = text.lines().collect();
            let mut out = Vec::new();
            for &(from, to) in keep {
                let to = to.min(lines.len());
                out.extend(lines[from..to].iter().map(|l| l.to_string()));
                if to < lines.len() {
                    out.push("...".into());
                }
            }
            out
        };
        let plain = cut(out(Ink::default()));
        let cols = plain.iter().map(|l| Span::raw(l.as_str()).width());
        let cols = cols.max().unwrap_or(0) as u16;
        let body = export::pre(&export::ansi(&cut(out(Ink::on())).join("\n")));
        self.write(name, cols, plain.len() as u16, &body);
    }

    /// `body`, lines of `pre` HTML, as a page `cols` by `rows` characters.
    fn write(&mut self, name: &str, cols: u16, rows: u16, body: &str) {
        let (fs, lh, pad) = FONT;
        let w = (f32::from(cols) * fs * 0.6).ceil() as u16 + 2 * pad;
        let h = rows * lh + 2 * pad;
        let html = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>\
             html,body{{margin:0;background:{BG}}}pre{{margin:0;padding:{pad}px;color:{FG};\
             font:{fs}px/{lh}px 'JetBrainsMono Nerd Font','JetBrains Mono',monospace}}\
             b{{width:22px;height:22px;border-radius:11px;background:#ff9e64;color:{BG};\
             font:bold 14px/22px sans-serif;text-align:center;box-shadow:0 0 0 3px {BG}}}\
             </style></head><body><pre>{body}</pre></body></html>\n"
        );
        let dir = PathBuf::from(TARGET).join("media");
        fs::write(dir.join(format!("{name}.html")), html).unwrap();
        let _ = writeln!(self.pages, "{name} {w} {h}");
    }

    /// A frame of the GIF, shown `secs` seconds.
    fn frame(&mut self, app: &mut App, secs: f32) {
        let name = format!("hero-{:02}", self.hero.lines().count() / 2 + 1);
        self.page(&name, &draw(app, SCREEN.0, SCREEN.1));
        let _ = writeln!(self.hero, "file '{name}.png'\nduration {secs}");
    }
}

/// `from` in the title line of `buf` replaced by `to`, the line kept right-aligned.
fn retitle(buf: &mut Buffer, from: &str, to: &str) {
    let cells: Vec<char> = (0..buf.area.width)
        .map(|x| buf[(x, 0)].symbol().chars().next().unwrap_or(' '))
        .collect();
    let from: Vec<char> = from.chars().collect();
    let Some(at) = cells.windows(from.len()).position(|w| w == from) else {
        return;
    };
    let shift = (from.len() - to.chars().count()) as u16;
    // The right part starts after the spaces that part it from the file name.
    let start = (1..at)
        .rev()
        .find(|&x| cells[x - 1] == ' ' && cells[x] == ' ');
    let (start, at) = (start.unwrap_or(0) as u16, at as u16);
    for x in (start..at).rev() {
        buf[(x + shift, 0)] = buf[(x, 0)].clone();
    }
    for x in start..start + shift {
        buf[(x, 0)].set_char(' ');
    }
    for (i, c) in to.chars().enumerate() {
        buf[(at + shift + i as u16, 0)].set_char(c);
    }
}

/// Moves the Board view's selection down to the conflict row of pin `pin`.
fn pick_conflict(app: &mut App, pin: &str, w: u16, h: u16) {
    app.focus = B::Nodes;
    // Up to the first row: Home stays in the section once the sections are open.
    loop {
        draw(app, w, h);
        let at = app.node_tree().selected().to_vec();
        press(app, K::Up);
        if app.node_tree().selected() == at.as_slice() {
            break;
        }
    }
    for _ in 0..400 {
        draw(app, w, h);
        match app.outline_to() {
            Some((super::nodes::To::Pin(p), _)) if p == pin => break,
            // A section too long to open at first, such as the pins of a big board.
            Some((super::nodes::To::None, true)) => {
                let t = app.node_tree();
                t.open(t.selected().to_vec());
                draw(app, w, h);
            }
            _ => {}
        }
        press(app, K::Down);
    }
}

/// The README's GIF and screenshots, from the RT1170 EVK build with every driver class on (781
/// nodes): one HTML page per screen in `target/media`, which `docs/media/make.sh` turns into
/// images.
#[test]
#[ignore = "writes target/media; run with docs/media/make.sh"]
fn media() {
    let dir = dtective::build_dir(BIG);
    let mut app = scanned(&dir).expect("the RT1170 EVK build");
    let mut m = Media::new(&dir);
    // No origin comments, so that the merged node's lines are not cut; Files names each origin.
    app.cfg.origin_comments = crate::tui::config::OriginComments::Hidden;
    // A wider Nodes block, so that tree rows, board rows and roles keep their ends.
    nodes_width(&mut app, 32);
    let typed = |app: &mut App, s: &str| s.chars().for_each(|c| press(app, K::Char(c)));

    // Open, type a filter, look at lpuart1's Sources with the API macros of two properties.
    m.frame(&mut app, 1.5);
    press(&mut app, K::Char('/'));
    for part in ["lp", "ua", "rt", "1"] {
        typed(&mut app, part);
        m.frame(&mut app, 0.3);
    }
    press(&mut app, K::Enter);
    for (prop, secs) in [("current-speed", 3.5), ("clocks", 2.5)] {
        cursor(&mut app, "lpuart1", Some(prop));
        // The cursor and the rows under it in view, as moving onto it leaves them.
        draw(&mut app, SCREEN.0, SCREEN.1);
        press(&mut app, K::Down);
        press(&mut app, K::Up);
        m.frame(&mut app, secs);
    }
    // The filter cleared, a disabled node whose driver is not built: the Kconfig chain.
    app.focus = B::Nodes;
    press(&mut app, K::Esc);
    cursor(&mut app, "dac", None);
    app.focus = B::Nodes;
    m.frame(&mut app, 3.5);
    // The Kind view, then the Board view at a pin that two nodes claim.
    press(&mut app, K::Char('v'));
    m.frame(&mut app, 1.5);
    press(&mut app, K::Char('v'));
    nodes_width(&mut app, 45);
    pick_conflict(&mut app, CONFLICT, SCREEN.0, SCREEN.1);
    m.frame(&mut app, 3.5);
    // The Problems panel over the nodes with problems, with the room it needs.
    problem_nodes(&mut app);
    app.problems.open = true;
    m.frame(&mut app, 4.0);
    // The concat demuxer takes the last frame's duration only when the frame follows it again.
    let last = m.hero.lines().nth_back(1).unwrap_or_default().to_string();
    let _ = writeln!(m.hero, "{last}");
    app.problems.open = false;
    press(&mut app, K::Char('!'));
    nodes_width(&mut app, 32);

    // The screenshots, each a block or a screen of its own. First the whole screen with a badge on
    // each block, then the tree filtered, for the quick start.
    app.set_view(NodeView::Tree);
    cursor(&mut app, "lpuart1", Some("current-speed"));
    app.txt.top = 0;
    app.focus = B::Nodes;
    let buf = draw(&mut app, SCREEN.0, SCREEN.1);
    let mark = |b| {
        let r = area(&app, b);
        (r.x + r.width - 5, r.y)
    };
    let mut marks: Vec<_> = [B::Nodes, B::Sources, B::Files, B::Kconfig, B::Context]
        .into_iter()
        .map(mark)
        .collect();
    marks.push((97, SCREEN.1 - 1));
    m.marked("screen", &buf, &marks);
    press(&mut app, K::Char('/'));
    typed(&mut app, "uart");
    let buf = draw(&mut app, SCREEN.0, SCREEN.1);
    m.page("find", &crop(&buf, area(&app, B::Nodes)));
    press(&mut app, K::Esc);
    cursor(&mut app, "dac", None);
    m.page("kconfig", &block(&mut app, B::Kconfig, 80));
    cursor(&mut app, "lpuart1", None);
    m.page("context", &block(&mut app, B::Context, 80));
    // The Board view alone, wide enough that conflict rows keep their users.
    app.set_view(NodeView::Board);
    nodes_width(&mut app, 60);
    pick_conflict(&mut app, CONFLICT, SCREEN.0, SCREEN.1);
    let buf = draw(&mut app, SCREEN.0, SCREEN.1);
    m.page("board", &crop(&buf, area(&app, B::Nodes)));
    nodes_width(&mut app, 45);
    problem_nodes(&mut app);
    app.problems.open = true;
    press(&mut app, K::Down);
    m.page("problems", &draw(&mut app, SCREEN.0, SCREEN.1));
    app.problems.open = false;
    press(&mut app, K::Char('!'));

    // The Sources block in each built-in colour palette, small enough for three side by side.
    app.set_view(NodeView::Tree);
    cursor(&mut app, "lpuart1", Some("clocks"));
    draw(&mut app, 116, 48);
    press(&mut app, K::Down);
    press(&mut app, K::Up);
    // Next colour palette saves into a config file of its own here.
    app.cfg.path = Some(PathBuf::from(TARGET).join("media/config.toml"));
    for p in Palette::ALL {
        let buf = draw(&mut app, 116, 48);
        m.page(
            &format!("palette-{}", p.name()),
            &crop(&buf, area(&app, B::Sources)),
        );
        app.next_palette();
        app.status.clear();
    }

    commands(&mut m, &app.p);

    // A node that three files write, the overlay last, with the property the overlay changes: its
    // Sources block from the first file to the merged node, and its Files block.
    let mut tsc = scanned(&dtective::build_dir(TSC)).expect("the TSC test build");
    tsc.cfg.origin_comments = crate::tui::config::OriginComments::Hidden;
    cursor(&mut tsc, "tsc", Some("st,pulse-generator-prescaler"));
    tsc.txt.top = 0;
    m.page("sources", &block(&mut tsc, B::Sources, 104));
    m.page("files", &block(&mut tsc, B::Files, 112));

    usage(&mut m, &mut app);

    let dir = PathBuf::from(TARGET).join("media");
    fs::write(dir.join("pages.txt"), &m.pages).unwrap();
    fs::write(dir.join("hero.txt"), &m.hero).unwrap();
}

/// The pictures of docs/usage.md, from the RT1170 EVK build in `app`: the narrow layout, the Kind
/// view, a pin row, a table of macros, a problem mark, the Kconfig block of a built driver and its
/// full entries, Context's build tooling, the palette, the help and a build error popup.
fn usage(m: &mut Media, app: &mut App) {
    let (w, h) = SCREEN;
    app.set_view(NodeView::Tree);
    nodes_width(app, 32);
    cursor(app, "lpuart1", None);
    app.focus = B::Nodes;
    // The title line cuts the build directory's name short at this width: the cut name made neutral.
    let mut buf = draw(app, 96, 40);
    let head: String = m.dir.chars().take(8).collect();
    let row: Vec<String> = (0..96).map(|x| buf[(x, 0)].symbol().to_string()).collect();
    if let Some(at) = (0..96 - 8).find(|&x| row[x..x + 8].concat() == head) {
        for x in at..96 {
            buf[(x as u16, 0)].set_char(' ');
        }
        for (i, c) in "build".chars().enumerate() {
            buf[(at as u16 + i as u16, 0)].set_char(c);
        }
    }
    m.page("layout-narrow", &buf);

    app.set_view(NodeView::Kind);
    nodes_width(app, 50);
    let buf = draw(app, w, h);
    m.page("nodes-kind", &crop(&buf, area(app, B::Nodes)));

    app.set_view(NodeView::Board);
    nodes_width(app, 45);
    pick_conflict(app, CONFLICT, 200, h);
    m.page("pin-row", &draw(app, 200, h));

    app.set_view(NodeView::Tree);
    nodes_width(app, 32);
    cursor(app, "nxp_mipi_connector", Some("gpio-map"));
    draw(app, 200, 50);
    press(app, K::Down);
    press(app, K::Up);
    let buf = draw(app, 200, 50);
    m.page("sources-table", &crop(&buf, area(app, B::Sources)));

    cursor(app, "lpspi1", Some("pinctrl-0"));
    m.page("problem-mark", &draw(app, w, h));

    cursor(app, "lpuart1", None);
    m.page("kconfig-built", &block(app, B::Kconfig, 80));
    app.focus = B::Kconfig;
    press(app, K::Char('?'));
    m.page("kconfig-entries", &boxed(&draw(app, w, h), "Info"));
    press(app, K::Esc);

    // The flash, which CMake, the linker script and the flash runner all use.
    cursor(app, "w25q512nw", None);
    m.page("context-tooling", &block(app, B::Context, 100));

    cursor(app, "lpuart1", None);
    app.focus = B::Nodes;
    press(app, K::Char(':'));
    "collapse".chars().for_each(|c| press(app, K::Char(c)));
    m.page("palette", &boxed(&draw(app, w, h), "Commands"));
    press(app, K::Esc);
    press(app, K::Char('?'));
    m.page("help", &boxed(&draw(app, w, h), "Help"));
    press(app, K::Esc);

    // The console's UART turned off in an overlay, as the a-console-off log's build had it.
    let logs = format!("{FIXTURES}/logs");
    let dts = fs::read_to_string(FIXTURE).unwrap().replace(
        r#"status = "okay";                             /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:166 */"#,
        r#"status = "disabled";                         /* in apps/a-console-off/boards/stm32mp135f_dk.overlay:4 */"#,
    );
    let doc = source::parse(&dts);
    let header = fs::read_to_string(format!("{logs}/devicetree_generated.h")).unwrap();
    let ctx = Context {
        labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
        doc,
        ords: explain::ords(&header),
        root: PathBuf::from(&logs),
        overlays: vec![format!("{logs}/apps/a-console-off/boards/stm32mp135f_dk.overlay").into()],
        ..Context::default()
    };
    let log = fs::read_to_string(format!("{logs}/a-console-off.log")).unwrap();
    let found = explain::explain(&log, &ctx);
    let mut cfg = Config::default();
    cfg.zephyr.base = Some(in_workspace(ZEPHYR).into());
    let mut e = App::open(Path::new(FIXTURE), None, cfg).unwrap();
    e.p.log = Some("build/build.log".into());
    e.p.explained = Some(Ok(found));
    e.refresh();
    e.popup = Popup::Build(0);
    let mut buf = boxed(&draw(&mut e, w, h), "Build error");
    let ws = dtective::workspace().unwrap_or_default();
    let rel = Path::new(&logs).strip_prefix(&ws).map(|p| p.to_path_buf());
    unprefix(&mut buf, &format!("{}/", rel.unwrap_or_default().display()));
    m.page("build-error", &buf);
}

/// The box drawn over `buf` whose title starts with `title`, border included.
fn boxed(buf: &Buffer, title: &str) -> Buffer {
    let at = |x: u16, y: u16| buf[(x, y)].symbol().to_string();
    let (w, h) = (buf.area.width, buf.area.height);
    let row = |y| (0..w).map(|x| at(x, y)).collect::<String>();
    let y = (0..h).find(|&y| row(y).contains(title)).expect(title);
    let cells: Vec<String> = (0..w).map(|x| at(x, y)).collect();
    let t = cells
        .iter()
        .map(String::as_str)
        .collect::<String>()
        .find(title)
        .unwrap();
    let t = cells
        .iter()
        .scan(0, |n, c| {
            *n += c.len();
            Some(*n)
        })
        .position(|n| n > t)
        .unwrap() as u16;
    let left = (0..t)
        .rev()
        .find(|&x| ["┌", "╭"].contains(&at(x, y).as_str()))
        .unwrap();
    let right = (t..w)
        .find(|&x| ["┐", "╮"].contains(&at(x, y).as_str()))
        .unwrap();
    let bottom = (y..h)
        .find(|&b| ["└", "╰"].contains(&at(left, b).as_str()))
        .unwrap();
    // The empty rows at the end of the box left out, its bottom border kept.
    let used = (y + 1..bottom)
        .rev()
        .find(|&r| (left + 1..right).any(|x| at(x, r) != " "));
    let last = used.unwrap_or(y) + 1;
    let mut out = crop(buf, Rect::new(left, y, right - left + 1, last - y + 1));
    for x in left..=right {
        out[(x - left, last - y)] = buf[(x, bottom)].clone();
    }
    out
}

/// The box `buf` with `prefix` taken out of every row, the rest of the row moved left inside the
/// right border.
fn unprefix(buf: &mut Buffer, prefix: &str) {
    let n = prefix.chars().count() as u16;
    let w = buf.area.width - 1;
    for y in 0..buf.area.height {
        loop {
            let cells: Vec<String> = (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect();
            let Some(at) = (0..w.saturating_sub(n))
                .find(|&x| cells[x as usize..(x + n) as usize].concat() == prefix)
            else {
                break;
            };
            for x in at..w {
                buf[(x, y)] = if x + n < w {
                    buf[(x + n, y)].clone()
                } else {
                    let mut c = buf[(x, y)].clone();
                    c.set_char(' ');
                    c
                };
            }
        }
    }
}

/// The first line of `text` that starts with `start`.
fn at(text: &str, start: &str) -> usize {
    text.lines().position(|l| l.starts_with(start)).unwrap()
}

/// The pictures of the README's command line examples, each cut short: node, problems, board and
/// pins of build `p`; diff of the TSC test build against itself with usart3 slower and spi1 on;
/// explain of a fixture log against the fixture.
fn commands(m: &mut Media, p: &Project) {
    let prop = Some("current-speed");
    let problems = report::problems(p);
    let r = report::node(p, p.find("lpuart1").unwrap(), prop, &problems);
    let node = |ink| text::node(ink, p, &r, prop);
    let end = at(&node(Ink::default()), "Kconfig entries") - 1;
    m.command("cli-node", &node, &[(0, end)]);

    let list = |ink| text::problems(ink, &problems);
    let plain = list(Ink::default());
    let keep = [
        (0, at(&plain, "  ▲ nxp_mipi")),
        (at(&plain, "conflict ·"), at(&plain, "  ✗ enet1g_mdio")),
    ];
    m.command("cli-problems", &list, &keep);

    let b = report::board(p, &|_| true);
    let board = |ink| text::board(ink, p, &b);
    let end = at(&board(Ink::default()), "Roles") - 1;
    m.command("cli-board", &board, &[(0, end)]);

    let rows = report::pins(p, &|_| true);
    let pins = |ink| text::pins(ink, p, &rows);
    let end = at(&pins(Ink::default()), "All pins") + 6;
    m.command("cli-pins", &pins, &[(0, end)]);

    let zephyr = dtective::config::Zephyr::default();
    let tsc = in_workspace(&dtective::build_dir(TSC));
    let open = |edits: &[(&str, &str)]| {
        let mut p = Project::open(Path::new(&tsc), None, &zephyr).expect("the TSC test build");
        for (from, to) in edits {
            assert!(p.merged_text.contains(from), "{from}");
            p.merged_text = p.merged_text.replace(from, to);
        }
        p.merged = source::parse(&p.merged_text);
        p.scan();
        p.check_all();
        p
    };
    let pr = open(&[
        (
            "0x1c200 >;                   /* in zephyr/boards/st/stm32u083c_dk/stm32u083c_dk.dts:64",
            "0x2580 >;                    /* in zephyr/boards/st/stm32u083c_dk/stm32u083c_dk.dts:64",
        ),
        (
            "\"disabled\";                    /* in zephyr/dts/arm/st/u0/stm32u0.dtsi:475",
            "\"okay\";                        /* in zephyr/dts/arm/st/u0/stm32u0.dtsi:475",
        ),
    ]);
    let d = report::diff(&open(&[]), &pr);
    let diff = |ink| text::diff(ink, &d);
    m.command("cli-diff", &diff, &[(0, usize::MAX)]);

    let doc = source::parse(&fs::read_to_string(FIXTURE).unwrap());
    let header = fs::read_to_string(format!("{FIXTURES}/logs/devicetree_generated.h")).unwrap();
    let ctx = Context {
        labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
        doc,
        ords: explain::ords(&header),
        root: format!("{FIXTURES}/logs").into(),
        ..Default::default()
    };
    let log = fs::read_to_string(format!("{FIXTURES}/logs/c-macros.log")).unwrap();
    let r = report::build_log("build.log".into(), &log, Path::new("build"), &ctx);
    let explain = |ink| text::explain(ink, &r);
    let end = at(&explain(Ink::default()), "build.log:64") - 1;
    m.command("cli-explain", &explain, &[(0, end)]);

    // `west build` with the Zephyr module: a compile that fails on a disabled UART, gcc's error in
    // gcc's colours, then what `dtective wrap` prints under it.
    let logs = format!("{FIXTURES}/logs");
    let dts = fs::read_to_string(FIXTURE).unwrap().replace(
        r#"status = "okay";                             /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:166 */"#,
        r#"status = "disabled";                         /* in apps/a-console-off/boards/stm32mp135f_dk.overlay:4 */"#,
    );
    let doc = source::parse(&dts);
    let app = format!("{logs}/apps/a-console-off");
    let ctx = Context {
        labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
        doc,
        ords: explain::ords(&header),
        root: logs.clone().into(),
        overlays: vec![format!("{app}/boards/stm32mp135f_dk.overlay").into()],
        ..Default::default()
    };
    let log = fs::read_to_string(format!("{logs}/a-console-off.log")).unwrap();
    let log = log.replace("/ws/apps/a-console-off", &app);
    let r = report::build_log(String::new(), &log, Path::new("build"), &ctx);
    let lines: Vec<&str> = log.lines().collect();
    let west = |ink: Ink| {
        let c = &ink.c;
        // gcc's colours: the place bold, error in red, note in cyan, the caret in green.
        let gcc = |l: &str| -> Line<'static> {
            let kinds = [(" error: ", c.error), (" note: ", c.reference)];
            if let Some((at, kind, fg)) = kinds
                .iter()
                .find_map(|&(k, fg)| l.split_once(k).map(|(a, _)| (a, k, fg)))
            {
                let rest = l[at.len() + kind.len()..].to_string();
                return Line::from(vec![
                    format!("{at} ").bold(),
                    kind.trim_start().to_string().fg(fg).bold(),
                    rest.into(),
                ]);
            }
            match l.split_once('|') {
                Some((n, t)) if t.trim_start().starts_with('^') => {
                    Line::from(vec![format!("{n}|").into(), t.to_string().fg(c.ok).bold()])
                }
                _ => Line::from(l.to_string()),
            }
        };
        let mut out = vec![
            Line::from(vec![
                "$ ".fg(c.muted),
                "west build -b stm32mp135f_dk app".bold(),
            ]),
            Line::from(lines[0].to_string()),
            Line::from(lines[1].trim_end().to_string().fg(c.error)),
        ];
        out.extend(lines[10..13].iter().map(|l| gcc(l)));
        out.push(Line::from("      ...".fg(c.muted)));
        out.extend(lines[25..28].iter().map(|l| gcc(l)));
        let text = ink.text(out) + "\n" + &text::wrapped(ink, &r);
        let text = text
            .replace(&app, "~/app")
            .replace("/ws/", "~/")
            .replace(&logs, "~");
        text.trim_end().to_string()
    };
    m.command("west-build", &west, &[(0, usize::MAX)]);
}

/// The Nodes block `pct` percent of the screen wide, so that its rows keep their ends.
fn nodes_width(app: &mut App, pct: u8) {
    app.cfg.layout.nodes_width = crate::tui::config::Percent(pct);
}

/// The tree of the nodes with problems in a narrow Nodes block, for the Problems panel.
fn problem_nodes(app: &mut App) {
    app.set_view(NodeView::Tree);
    app.focus = B::Nodes;
    press(app, K::Char('!'));
    nodes_width(app, 20);
}

/// A pin of the RT1170 EVK that two enabled nodes claim.
const CONFLICT: &str = "GPIO_AD_31";

/// The Tree and Kind views on a build with board-local nodes, `nrf52840_reset` selected.
fn board_local(g: &mut Gallery) {
    g.section("Board-local · nRF9160 DK hello_world (wide)");
    let Some(mut app) = scanned(&dtective::build_dir(LOCAL)) else {
        return g.note("Board-local".into(), format!("no build at {LOCAL}"));
    };
    for v in [NodeView::Tree, NodeView::Kind] {
        cursor(&mut app, "nrf52840_reset", None);
        app.focus = B::Nodes;
        app.set_view(v);
        let buf = draw(&mut app, 160, 45);
        g.tile(format!("{v:?} · 160x45"), crop(&buf, area(&app, B::Nodes)));
    }
}

/// The RT1170 EVK build with every driver class on, the biggest Zephyr devicetree (781 nodes,
/// 569 of them pin control): the Files block of some nodes, Context and Kconfig for some,
/// the Problems panel, layouts at 200x50 and the tree filtered.
fn rt1170(g: &mut Gallery) {
    let name = "RT1170 EVK (big/mimxrt1170_evk-all)";
    g.section(&format!("{name} · Files"));
    let Some(mut app) = scanned(&dtective::build_dir(BIG)) else {
        return g.note("RT1170".into(), format!("no build at {BIG}"));
    };
    draw(&mut app, 200, 50);
    let w = area(&app, B::Files).width;
    let cases = [
        ("uart", "lpuart1".into(), Some("current-speed")),
        ("pinctrl state", "pinmux_lpuart1".into(), None),
        ("pin", "iomuxc_gpio_ad_24_lpuart1_tx".into(), None),
        ("flash", "w25q512nw".into(), Some("reg")),
        ("partition", "slot0_partition".into(), Some("reg")),
        ("root", "/".into(), Some("model")),
    ];
    info(g, &mut app, B::Files, &cases, w);

    g.section(&format!("{name} · Context and Kconfig"));
    let cases = [
        ("no other SoC's defconfig", "lpuart2".into(), None),
        ("required by, in path order", "ccm".into(), None),
        ("long code lines", "w25q512nw".into(), None),
        ("pinctrl state", "pinmux_lpuart1".into(), None),
        ("pin node", "iomuxc_gpio_ad_24_lpuart1_tx".into(), None),
        ("gpio-nexus", "nxp_mipi_connector".into(), None),
    ];
    info(g, &mut app, B::Context, &cases, w);
    let cases = [
        ("driver on", "lpuart2".into(), None),
        ("simple-bus", "/soc".into(), None),
        ("i2c with a child device", "lpi2c5".into(), None),
        ("flash", "w25q512nw".into(), None),
        ("ethernet phy", "phy".into(), None),
        ("container without binding", "snvs".into(), None),
    ];
    info(g, &mut app, B::Kconfig, &cases, w);

    g.section(&format!("{name} · screens at 200x50"));
    app.problems.open = true;
    g.tile("Problems panel".into(), draw(&mut app, 200, 50));
    app.problems.open = false;
    cursor(&mut app, "w25q512nw", Some("reg"));
    g.tile("columns · w25q512nw reg".into(), draw(&mut app, 200, 50));

    g.section(&format!("{name} · Nodes views (lpuart1)"));
    node_views(g, &mut app, "lpuart1", 200, 50, false);
    for v in [NodeView::Kind, NodeView::Board] {
        app.set_view(v);
        g.tile(format!("{v:?} · whole screen"), draw(&mut app, 200, 50));
    }
    app.set_view(NodeView::Tree);

    // A deep node selected, then a filter it does not match.
    cursor(&mut app, "iomuxc_gpio_ad_25_lpuart1_rx", None);
    app.focus = B::Nodes;
    press(&mut app, K::Char('/'));
    "lpuart1".chars().for_each(|c| press(&mut app, K::Char(c)));
    let buf = draw(&mut app, 200, 50);
    g.tile(
        "tree filtered: lpuart1".into(),
        crop(&buf, area(&app, B::Nodes)),
    );
    // Find by a pin, an address, a bus and an interrupt, each with its reason.
    for v in [NodeView::Tree, NodeView::Kind, NodeView::Board] {
        app.set_view(v);
        for q in ["GPIO_AD_31", "0x4007c000", "lpi2c1", "irq 20"] {
            press(&mut app, K::Esc);
            press(&mut app, K::Char('/'));
            q.chars().for_each(|c| press(&mut app, K::Char(c)));
            let buf = draw(&mut app, 240, 50);
            g.tile(
                format!("{v:?} found: {q}"),
                crop(&buf, area(&app, B::Nodes)),
            );
        }
    }
    app.set_view(NodeView::Tree);
    press(&mut app, K::Esc);
    let buf = draw(&mut app, 200, 50);
    g.tile("tree after Esc".into(), crop(&buf, area(&app, B::Nodes)));
}

/// The Board view of a board with pin conflicts, of one with many GPIO ports, of an Atmel and of a
/// Nordic one, at 80x30 and 200x50: the first grid line selected, then the first pin under it
/// picked.
fn pin_grids(g: &mut Gallery) {
    g.section("Board pin grid");
    for dir in [NUCLEO, BIG, SAM, NRF] {
        let name = dir.rsplit("builds/").next().unwrap_or(dir);
        let Some(mut app) = scanned(&dtective::build_dir(dir)) else {
            g.note(format!("pin grid · {name}"), format!("no build at {dir}"));
            continue;
        };
        for (w, h) in [(80, 30), (200, 50)] {
            app.focus = B::Nodes;
            app.set_view(NodeView::Board);
            draw(&mut app, w, h);
            press(&mut app, K::Home);
            for _ in 0..200 {
                match app.outline_to() {
                    Some((super::nodes::To::Grid(_), _)) => break,
                    // A section too long to open at first, such as the pins of a big board.
                    Some((super::nodes::To::None, true)) => {
                        let t = app.node_tree();
                        t.open(t.selected().to_vec());
                        draw(&mut app, w, h);
                    }
                    _ => {}
                }
                press(&mut app, K::Down);
            }
            g.tile(
                format!("{name} · grid line · {w}x{h}"),
                draw(&mut app, w, h),
            );
            // The tree moves over the rows it last drew.
            press(&mut app, K::Enter);
            draw(&mut app, w, h);
            press(&mut app, K::Down);
            app.focus = B::Nodes;
            g.tile(
                format!("{name} · a pin picked · {w}x{h}"),
                draw(&mut app, w, h),
            );
            press(&mut app, K::Up);
            press(&mut app, K::Enter);
        }
    }
}

/// The Problems panel on the fixtures, then the build error popup for each fixture log.
/// The Problems panel on the kernel log fixture: the pin conflict the kernel refused too, the
/// boot rows, and each line's popup.
fn kernel_log(g: &mut Gallery) {
    let dir = format!("{FIXTURES}/linux/dmesg");
    let log = PathBuf::from(format!("{dir}/boot.log"));
    let mut app = App::open(
        Path::new(&format!("{dir}/board.dtb")),
        Some(log),
        Config::default(),
    )
    .unwrap();
    settle(&mut app);
    app.problems.open = true;
    g.tile(
        "panel · first row (conflict)".into(),
        draw(&mut app, 160, 45),
    );
    press(&mut app, K::Down);
    g.tile("panel · first boot row".into(), draw(&mut app, 160, 45));
    let n = app.p.explained.iter().flatten().flatten().count();
    for i in 0..n {
        app.popup = Popup::Build(i);
        g.tile(format!("popup · line {}", i + 1), draw(&mut app, 160, 45));
    }
    app.popup = Popup::None;
}

fn problems(g: &mut Gallery) {
    if !Path::new(&in_workspace(ZEPHYR)).is_dir() {
        return g.note("Problems".into(), format!("no Zephyr tree at {ZEPHYR}"));
    }
    let open = |file: &str, log: Option<PathBuf>| {
        let mut cfg = Config::default();
        cfg.zephyr.base = Some(in_workspace(ZEPHYR).into());
        let mut app = App::open(Path::new(file), log, cfg).unwrap();
        settle(&mut app);
        app.problems.open = true;
        app
    };
    let mut app = open(FIXTURE, None);
    g.tile(
        "panel · zephyr.dts · first row".into(),
        draw(&mut app, 160, 45),
    );
    let found = injected(&app);
    app.p.checks.extend(found);
    app.refresh();
    // The boot row is last, the two override rows above it.
    for (key, case) in [
        (K::End, "not ready at boot"),
        (K::Up, "an overlay not read"),
        (K::Up, "a write replaced later"),
    ] {
        press(&mut app, key);
        let title = format!("panel · zephyr.dts + override and boot rows (injected) · {case}");
        g.tile(title, draw(&mut app, 160, 45));
    }
    let faults = format!("{FIXTURES}/faults.dts");
    let log = PathBuf::from(format!("{FIXTURES}/logs/a-console-off.log"));
    let mut app = open(&faults, Some(log));
    g.tile(
        "panel · faults.dts + a-console-off.log · first row".into(),
        draw(&mut app, 160, 45),
    );
    press(&mut app, K::Down);
    g.tile(
        "panel · faults.dts · second row".into(),
        draw(&mut app, 160, 45),
    );
    press(&mut app, K::End);
    g.tile(
        "panel · faults.dts · last row (build error)".into(),
        draw(&mut app, 160, 45),
    );

    // Each log against the fixture tree as its broken build left it, as in explain's tests.
    let logs = format!("{FIXTURES}/logs");
    let overlay = |a: &str| PathBuf::from(format!("{logs}/apps/{a}/boards/stm32mp135f_dk.overlay"));
    let mut names: Vec<PathBuf> = fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    names.sort();
    let header = fs::read_to_string(format!("{logs}/devicetree_generated.h")).unwrap();
    for path in names {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let mut dts = fs::read_to_string(FIXTURE).unwrap();
        let edit: Option<(&str, &str)> = match name.as_str() {
            "a-console-off" => Some((
                r#"status = "okay";                             /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:166 */"#,
                r#"status = "disabled";                         /* in apps/a-console-off/boards/stm32mp135f_dk.overlay:4 */"#,
            )),
            "b-no-alias" => Some((
                "\t\tled0 = &blue_led_1; /* in zephyr/boards/st/stm32mp135f_dk/stm32mp135f_dk.dts:65 */\n",
                "",
            )),
            _ => None,
        };
        if let Some((from, to)) = edit {
            dts = dts.replace(from, to);
        }
        let doc = source::parse(&dts);
        let mut ctx = Context {
            labels: doc.walk().flat_map(|n| n.labels.clone()).collect(),
            doc,
            ords: explain::ords(&header),
            root: PathBuf::from(&logs),
            ..Context::default()
        };
        match name.as_str() {
            "a-console-off" => ctx.overlays = vec![overlay(&name)],
            "c2-chosen" => ctx.overlay = Some(overlay(&name)),
            _ => {}
        }
        let log = fs::read_to_string(&path)
            .unwrap()
            .replace("/ws/apps", &format!("{logs}/apps"));
        let found = explain::explain(&log, &ctx);
        if found.is_empty() {
            g.note(format!("build popup · {name}.log"), "nothing explained");
        }
        app.p.log = Some(path.clone());
        let n = found.len();
        app.p.explained = Some(Ok(found));
        app.refresh();
        for i in 0..n {
            app.popup = Popup::Build(i);
            let buf = draw(&mut app, 160, 45);
            g.tile(format!("build popup · {name}.log · error {}", i + 1), buf);
        }
        app.popup = Popup::None;
    }
}

/// One problem of each kind the effect checks find, as an MP135 application with
/// `boards/stm32mp135f_dk.overlay`, `extra.overlay` and an unread `_a7` overlay would get them,
/// on `app`'s uart4. The overlays do not exist, so a row quotes the merged line.
fn injected(app: &App) -> Vec<Problem> {
    let overlay = "app/boards/stm32mp135f_dk.overlay";
    let uart4 = app.p.merged.find_label("uart4");
    let speed = uart4
        .and_then(|n| n.prop("current-speed"))
        .map_or(0, |p| p.row);
    let at = |file: &str, line| {
        Some(dtective::source::Origin {
            file: file.into(),
            line,
        })
    };
    let p = |severity, kind, node: &str, message: &str, why: &str, fix: &str, at, edit| Problem {
        severity,
        kind,
        node: node.into(),
        property: None,
        message: message.into(),
        why: why.into(),
        fix: fix.into(),
        at,
        row: if kind == Check::Override && !node.is_empty() {
            speed
        } else {
            0
        },
        edit,
        chain: match kind {
            Check::Boot => ["uart4", "rctl", "is disabled"].map(String::from).into(),
            _ => Vec::new(),
        },
    };
    vec![
        p(
            Severity::Note,
            Check::Override,
            "/soc/serial@40010000",
            "current-speed = <9600> is replaced by <115200> in extra.overlay:2",
            "A later write of the same property wins, so this line has no effect.",
            "remove this line, or set the value in extra.overlay:2",
            at(overlay, 2),
            None,
        ),
        p(
            Severity::Warning,
            Check::Override,
            "",
            "boards/stm32mp135f_dk_a7.overlay is not read: this build reads \
             boards/stm32mp135f_dk.overlay, extra.overlay",
            "Zephyr reads stm32mp135f_dk_a7.overlay in place of stm32mp135f_dk.overlay only when \
             the build sets FILE_SUFFIX=a7.",
            "build with -DFILE_SUFFIX=a7 to use it; this board reads boards/stm32mp135f_dk.overlay",
            at("app/boards/stm32mp135f_dk_a7.overlay", 1),
            None,
        ),
        p(
            Severity::Error,
            Check::Boot,
            "/soc/serial@40010000",
            "uart4 not ready at boot: rctl is disabled",
            "uart4's driver takes rctl as a device, and Zephyr makes devices only for okay nodes.",
            &format!("set status = \"okay\" on rctl in {overlay}"),
            at("zephyr/dts/arm/st/mp13/stm32mp13.dtsi", 691),
            Some(Edit::Enable("/soc/rcc@50000000/reset-controller".into())),
        ),
    ]
}
