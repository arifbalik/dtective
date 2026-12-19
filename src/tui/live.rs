//! A live tree in the explorer: the snapshot's time in the title, `r` reading it again, the
//! state mark after each node's name and the `driver` section of Context.

use dtective::live::{self, Mark, Module, Seen};
use dtective::project::Tree;
use dtective::source::Node;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};

use super::App;
use crate::tui::config::Colors;

/// The mark of a state and its colour.
fn mark(c: &Colors, m: Mark) -> Span<'static> {
    match m {
        Mark::Bound | Mark::SetUpAtBoot => "●".fg(c.ok),
        Mark::NoDriver => "○".fg(c.warning),
        Mark::Deferred => "◐".fg(c.warning),
        Mark::NoDevice => "·".fg(c.muted),
        Mark::Unknown => "?".fg(c.muted),
    }
}

/// The `driver` section's lines, under its title, then the modules that would drive the node.
pub(super) fn driver_lines(c: &Colors, seen: &[Seen], modules: &[Module]) -> Vec<Line<'static>> {
    let mut out = vec![super::dim(c, "driver")];
    for s in seen {
        if s.state == Mark::NoDevice {
            out.push(super::dim(c, "  · no device"));
            continue;
        }
        let what = s.words("");
        out.push(Line::from(vec![
            "  ".into(),
            mark(c, s.state),
            format!(" {what}").into(),
        ]));
        if let Some(r) = &s.reason {
            out.push(Line::from(format!("    {r}").fg(c.warning)));
        }
    }
    out.extend(
        modules
            .iter()
            .map(|m| super::dim(c, format!("    {}", m.words))),
    );
    out
}

impl App {
    /// The node's state on a live tree, as a mark after its name.
    pub(super) fn live_mark(&self, n: &Node) -> Option<Span<'static>> {
        let m = mark(&self.cfg.colors, self.p.live.as_ref()?.mark(n)?);
        Some(Span::styled(format!(" {}", m.content), m.style))
    }

    /// The title's right part on a live tree: the board's model, the host and when it was read.
    pub(super) fn live_title(&self) -> Line<'static> {
        let (c, Some(l)) = (&self.cfg.colors, &self.p.live) else {
            return Line::default();
        };
        let root = self.p.merged.find_path("/");
        let model = root.and_then(|n| n.prop("model")?.strs().next().map(String::from));
        let mut sp: Vec<Span> = model.into_iter().map(|m| m.bold()).collect();
        let from = l.host().map(|_| l.source.clone());
        for part in from.into_iter().chain([format!("read {} ", l.time())]) {
            if !sp.is_empty() {
                sp.push(" · ".fg(c.muted));
            }
            sp.push(part.into());
        }
        Line::from(sp)
    }

    /// The status line's own line on a live tree whose debugfs or module files cannot be read.
    pub(super) fn live_note(&self) -> Option<String> {
        let debugfs = dtective::report::no_debugfs(&self.p).map(|on| {
            format!("/sys/kernel/debug cannot be read{on}: deferred probes show as ?, pins as the tree claims them")
        });
        let modules = self.p.live.as_ref().and_then(|l| l.modules_note());
        let notes: Vec<String> = debugfs.into_iter().chain(modules).collect();
        (!notes.is_empty()).then(|| notes.join(" · "))
    }

    /// The Sources banner of a tree read from a blob, which has no origins: the blob and where it
    /// was read, then why.
    pub(super) fn blob_banner(&self) -> Option<(String, String)> {
        if self.p.tree != Tree::Blob {
            return None;
        }
        let file = self.p.dts.file_name().unwrap_or_default().to_string_lossy();
        let (head, from) = match &self.p.live {
            Some(l) => (
                live::FDT.to_string(),
                l.host().map(|_| format!(" · {}", l.source)),
            ),
            None => (file.into_owned(), None),
        };
        let why = self.p.no_origins.as_deref().map(|w| format!(": {w}"));
        let tail = format!(
            "{} · blob, no file:line origins{}",
            from.unwrap_or_default(),
            why.unwrap_or_default()
        );
        Some((head, tail))
    }

    /// Read the live tree again, and say when and which nodes changed state; any other tree is
    /// reloaded.
    pub(super) fn reread(&mut self) {
        let was = self.p.live.as_ref().map(|l| l.snap.clone());
        self.reload();
        self.reread_note(was);
    }

    /// The status line after a re-read from snapshot `was`, unless the read failed and said why.
    fn reread_note(&mut self, was: Option<live::Snapshot>) {
        let (Some(was), Some(l), true) = (was, &self.p.live, self.status.is_empty()) else {
            return;
        };
        let mut line = format!("re-read {}", l.time());
        for (name, a, b) in l.moved(&was, &self.p.merged) {
            line.push_str(&format!(" · {name} {} → {}", a.word(), b.word()));
        }
        self.status = line;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use dtective::live::{Deferred, Device, Live, Modules, Snapshot};
    use dtective::project::Project;
    use ratatui::crossterm::event::KeyCode as K;

    use super::App;
    use crate::tui::config::Config;
    use crate::tui::tests::{draw, has, press, text, uart4};

    const BOARD: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/linux/live/board.dtb"
    );

    /// The board fixture as the live tree of `ssh:root@board`: the uart bound, the touch
    /// controller deferred (or, without `debugfs`, maybe), the crc with no driver, the connector
    /// with no device; the touch controller selected.
    pub(in crate::tui) fn board(debugfs: bool) -> App {
        let mut p = Project::open(Path::new(BOARD), None, &Default::default()).unwrap();
        let device = |node: &str, name: &str, driver: Option<&str>| Device {
            node: node.into(),
            name: name.into(),
            driver: driver.map(String::from),
        };
        let reason = Some("acme-touch: waiting for regulator".into());
        let snap = Snapshot {
            // A fixed time, so the gallery's tiles stay the same.
            read_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            fdt: std::fs::read(BOARD).unwrap(),
            devices: vec![
                device("/soc", "soc", Some("simple-pm-bus")),
                device("/soc/crc@3000", "3000.crc", None),
                device("/soc/i2c@2000", "2000.i2c", Some("acme-i2c")),
                device("/soc/i2c@2000/touch@5d", "0-005d", None),
                device("/soc/serial@1000", "1000.serial", Some("acme-uart")),
            ],
            deferred: debugfs.then(|| {
                vec![Deferred {
                    name: "0-005d".into(),
                    reason,
                }]
            }),
            config: Some("CONFIG_ACME_UART=y\n".into()),
            pins: Default::default(),
            modules: modules(debugfs),
        };
        let source = "ssh:root@board".into();
        p.live = Some(Live {
            source,
            snap,
            labels: Default::default(),
            build: None,
            boot: Default::default(),
            log: None,
        });
        let mut app = App::with(p, Config::default());
        let n = app.p.merged.find_path("/soc/i2c@2000/touch@5d").unwrap();
        let at = app.p.merged.path_at(n.row);
        app.reveal(at);
        app
    }

    /// The board's module files: the uart's driver built in, the touch controller's module
    /// loaded, the connector's not; unreadable when not `read`.
    fn modules(read: bool) -> Modules {
        let alias = |a: &str, m: &str| (format!("of:N*T*C{a}"), m.to_string());
        Modules {
            release: "7.2.13".into(),
            aliases: read.then(|| {
                vec![
                    alias("acme,uart", "acme_uart"),
                    alias("acme,touchC*", "acme_touch"),
                    alias("usb-c-connector", "tcpm"),
                ]
            }),
            builtin: [(
                "acme_uart".into(),
                Some("drivers/tty/serial/acme-uart".into()),
            )]
            .into(),
            loaded: vec!["acme_touch".into()],
        }
    }

    /// The pins fixture as the live tree of `ssh:root@board`, in the Board view with every row
    /// open: the uart's PD6 as the tree says, the camera's PD0 free for want of a driver, PA9
    /// held by the disabled usart1, PD3 by a program, the LED's PA13 requested; without
    /// `debugfs` no pin read.
    pub(in crate::tui) fn pins(debugfs: bool) -> App {
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/live/pins.dtb"
        );
        let mut p = Project::open(Path::new(dtb), None, &Default::default()).unwrap();
        let debug = "@deferred\n\
            @pinmux soc:pinctrl@50002000\n\
            Pinmux settings per pin\n\
            Format: pin (name): mux_owner|gpio_owner (strict) hog?\n\
            pin 0 (PA0): UNCLAIMED\n\
            pin 9 (PA9): device 4c000000.serial function af7 group PA9\n\
            pin 13 (PA13): GPIO GPIOA:525\n\
            pin 48 (PD0): UNCLAIMED\n\
            pin 51 (PD3): GPIO GPIOD:563\n\
            pin 54 (PD6): device 40010000.serial function af8 group PD6\n\
            @gpio\n\
            gpiochip0: 16 GPIOs, parent: platform/soc:pinctrl@50002000, GPIOA:\n \
            gpio-0   (PA0                 )\n \
            gpio-13  (PA13                |red:status          ) out hi ACTIVE LOW\n\n\
            gpiochip3: GPIOs 560-575, parent: platform/soc:pinctrl@50002000, GPIOD:\n \
            gpio-563 (PD3                 |gpioset             ) out hi \n";
        let debug = if debugfs {
            debug
        } else {
            "@deferred unreadable\n"
        };
        let fdt = std::fs::read(dtb).unwrap();
        let out = [
            b"@devices\n",
            debug.as_bytes(),
            b"@config absent\n@fdt\n",
            &fdt,
        ]
        .concat();
        let mut snap = dtective::live::parse(&out, SystemTime::UNIX_EPOCH).unwrap();
        let device = |node: &str, name: &str, driver: Option<&str>| Device {
            node: node.into(),
            name: name.into(),
            driver: driver.map(String::from),
        };
        snap.devices = vec![
            device("/leds", "leds", Some("leds-gpio")),
            device("/soc/dcmipp@5a000000", "5a000000.dcmipp", None),
            device(
                "/soc/pinctrl@50002000",
                "soc:pinctrl@50002000",
                Some("stm32mp135-pinctrl"),
            ),
            device(
                "/soc/pinctrl@50002000/gpio@50002000",
                "gpiochip0",
                Some("gpio_stub_drv"),
            ),
            device(
                "/soc/pinctrl@50002000/gpio@50005000",
                "gpiochip3",
                Some("gpio_stub_drv"),
            ),
            device(
                "/soc/serial@40010000",
                "40010000.serial",
                Some("stm32-usart"),
            ),
            device(
                "/soc/serial@4c000000",
                "4c000000.serial",
                Some("stm32-usart"),
            ),
        ];
        let source = "ssh:root@board".into();
        p.live = Some(Live {
            source,
            snap,
            labels: Default::default(),
            build: None,
            boot: Default::default(),
            log: None,
        });
        let mut app = App::with(p, Config::default());
        app.focus = crate::tui::config::Block::Nodes;
        app.set_view(crate::tui::config::NodeView::Board);
        draw(&mut app, 220, 55);
        app.fold_outline(true);
        app
    }

    /// Moves the Board view's selection to pin `pin`.
    pub(in crate::tui) fn pick(app: &mut App, pin: &str) {
        press(app, K::Home);
        for _ in 0..40 {
            draw(app, 220, 55);
            if matches!(app.outline_to(), Some((crate::tui::nodes::To::Pin(p), _)) if p == pin) {
                return;
            }
            press(app, K::Down);
        }
        panic!("no row for {pin}");
    }

    /// The live pin map: a mark where the kernel tells otherwise, in the grid and on the row
    /// with what it says, Context with the kernel's lines and why, and `pins` as text; without
    /// debugfs the tree's pins and a line that says so.
    #[test]
    fn live_pins() {
        let mut app = pins(true);
        let screen = |app: &mut App| {
            text(
                &draw(app, 220, 55),
                ratatui::layout::Rect::new(0, 0, 220, 55),
            )
        };
        let all = screen(&mut app);
        has(
            &all,
            &[
                "Pins · 4 used · 1 conflict · 3 differ from the kernel",
                "PA ········ ·▲···✗··",
                "PD ○··▲··●· ········",
                "PA9  ▲ dcmipp@5a000000 AF13 · serial@4c000000 AF7│",
                "PA13 ✗ led-red · button-user · kernel: red:status",
                "PD0  ○ dcmipp@5a000000 AF13 · kernel: UNCLAIMED",
                "PD3  ▲ kernel: gpioset out hi",
                "PD6    serial@40010000 AF8",
            ],
        );
        let c = app.cfg.colors;
        let buf = draw(&mut app, 220, 55);
        let (y, line) = (all.lines().enumerate())
            .find(|(_, l)| l.contains("PD0  ○"))
            .unwrap();
        let x = line[..line.find("○").unwrap()].chars().count();
        assert_eq!(buf[(x as u16, y as u16)].fg, c.warning);
        let cases = [
            (
                "PA9",
                &[
                    "kernel",
                    "  ▲ pin 9 (PA9): device 4c000000.serial function af7 group PA9",
                    "4c000000.serial is serial@4c000000, which the tree connects to PA9 and has disabled",
                ][..],
            ),
            (
                "PA13",
                &[
                    "    pin 13 (PA13): GPIO GPIOA:525",
                    "     gpio-13  (PA13                |red:status          ) out hi ACTIVE LOW",
                ],
            ),
            (
                "PD0",
                &[
                    "  ○ pin 48 (PD0): UNCLAIMED",
                    "    no driver bound to 5a000000.dcmipp",
                ],
            ),
            (
                "PD3",
                &[
                    "    no node in the tree claims it",
                    "  ▲ pin 51 (PD3): GPIO GPIOD:563",
                    "    no node in the tree names the consumer gpioset",
                ],
            ),
        ];
        for (pin, want) in cases {
            pick(&mut app, pin);
            let lines: Vec<String> = (app.pin_context().iter()).map(|l| l.to_string()).collect();
            has(&lines.join("\n"), want);
        }
        let rows = dtective::report::pins(&app.p, &|_| true);
        let json = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(json["kernel"]["differs"], "other", "{json}");
        assert_eq!(json["kernel"]["mux"]["device"], "4c000000.serial", "{json}");
        let text = crate::tui::text::pins(Default::default(), &app.p, &rows);
        assert_eq!(
            text,
            "4 pins used · 1 conflict · 3 differ from the kernel\n\
             \n\
             Conflicts: two enabled nodes request the same pin, the second request fails\n  \
             PA13\n    \
             ✗ led-red      gpios\n    \
             ✗ button-user  gpios\n      \
             kernel pin 13 (PA13): GPIO GPIOA:525 · red:status out hi ACTIVE LOW\n\
             \n\
             Kernel differs: what /sys/kernel/debug on board says holds the pin\n  \
             ○ dcmipp@5a000000  1 pin UNCLAIMED  PD0  no driver bound to 5a000000.dcmipp\n  \
             ▲ PA9  tree dcmipp@5a000000 AF13 · kernel device 4c000000.serial function af7  \
             4c000000.serial is serial@4c000000, which the tree connects to PA9 and has disabled\n  \
             ▲ PD3  tree nothing · kernel GPIO GPIOD:563 · gpioset out hi  \
             no node in the tree names the consumer gpioset\n\
             \n\
             All pins\n  \
             PIN    USED BY                                                KERNEL\n  \
             PA9    dcmipp@5a000000 AF13 · serial@4c000000 AF7 (disabled)  4c000000.serial af7\n  \
             PA13 ✗ led-red · button-user                                  red:status out hi ACTIVE LOW\n  \
             PD0    dcmipp@5a000000 AF13                                   UNCLAIMED\n  \
             PD3                                                           gpioset out hi\n  \
             PD6    serial@40010000 AF8                                    40010000.serial af8\n"
        );

        let mut blind = pins(false);
        has(
            &screen(&mut blind),
            &[
                "Pins · 4 used ",
                "tree only: no debugfs on board",
                "PD0    dcmipp@5a000000 AF13 ",
            ],
        );
        pick(&mut blind, "PD0");
        let lines: Vec<String> = (blind.pin_context().iter())
            .map(|l| l.to_string())
            .collect();
        has(
            &lines.join("\n"),
            &["kernel", "    /sys/kernel/debug cannot be read on board"],
        );
        let rows = dtective::report::pins(&blind.p, &|_| true);
        let text = crate::tui::text::pins(Default::default(), &blind.p, &rows);
        assert!(
            text.starts_with(
                "4 pins used · 1 conflict\n\
                 /sys/kernel/debug cannot be read on board: pins show as the tree claims them\n\
                 \nConflicts"
            ),
            "{text}"
        );
    }

    /// What cannot be told is not marked: with GPIOD's chip listing its lines its own way, the
    /// camera's PD0 and the program's PD3 are not known, and a pin of a controller the tree does
    /// not decode shows by the kernel's name alone; a decoded controller's pin that no GPIO line
    /// names shows by the kernel's name too, and is marked.
    #[test]
    fn live_pins_unread() {
        let mut app = pins(true);
        let dtb = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/linux/live/pins.dtb"
        );
        let debug = "@devices\n@deferred\n\
            @pinmux other\n\
            pin 1 (X1): device leds function led group x1\n\
            @pinmux soc:pinctrl@50002000\n\
            pin 400 (PZ0): device 40010000.serial function af8 group PZ0\n\
            @gpio\n\
            gpiochip3: GPIOs 560-575, parent: platform/soc:pinctrl@50002000, GPIOD:\n \
            gpio48  : in  low func0 2mA no pull\n\
            @config absent\n@fdt\n";
        let out = [debug.as_bytes(), &std::fs::read(dtb).unwrap()].concat();
        let more = dtective::live::parse(&out, SystemTime::UNIX_EPOCH)
            .unwrap()
            .pins;
        assert_eq!(more.unread[0].lines, 16);
        let live = app.p.live.as_mut().unwrap();
        live.snap.pins.mux.extend(more.mux);
        live.snap.pins.gpio.retain(|g| g.chip != "gpiochip3");
        live.snap.pins.unread = more.unread;
        let rows = dtective::report::pins(&app.p, &|_| true);
        let text = crate::tui::text::pins(Default::default(), &app.p, &rows);
        has(
            &text,
            &[
                "4 pins used · 1 conflict · 2 differ from the kernel\n",
                "  ▲ PZ0  tree nothing · kernel device 40010000.serial function af8  \
                 40010000.serial is serial@40010000, which the tree connects to PD6\n",
                "  PD0    dcmipp@5a000000 AF13                                   not known\n",
                "  PD3                                                           GPIO GPIOD:563\n",
                "  X1                                                            leds led\n",
            ],
        );
        assert!(!text.contains("○"), "{text}");
        app.nodes.forget();
        draw(&mut app, 220, 55);
        app.fold_outline(true);
        for (pin, want) in [
            (
                "PD0",
                &[
                    "    pin 48 (PD0): UNCLAIMED",
                    "    gpiochip3 lists its lines its own way: what holds them is not known",
                ][..],
            ),
            (
                "X1",
                &[
                    "X1\nkernel\n    pin 1 (X1): device leds function led group x1",
                    "    other not decoded yet: the tree's claims are not known",
                ],
            ),
        ] {
            pick(&mut app, pin);
            let lines: Vec<String> = (app.pin_context().iter()).map(|l| l.to_string()).collect();
            has(&lines.join("\n"), want);
        }
    }

    /// The live screen: the read time in the title, the banner, a mark after each name, the
    /// driver section, the Kconfig line and `r` in the footer; without debugfs the marks that
    /// cannot be told read `?` and the status line says why. A file's footer has no `r`.
    #[test]
    fn live_screen() {
        let mut app = board(true);
        let buf = draw(&mut app, 220, 55);
        let all = text(&buf, buf.area);
        has(
            &all,
            &[
                " dtective  /sys/firmware/fdt ",
                "Acme Test Board · ssh:root@board · read ",
                "══ /sys/firmware/fdt · ssh:root@board · blob, no file:line origins ══",
                "soc ●  simple-bus",
                "serial@1000 ●  acme,uart",
                "touch@5d ◐  acme,touch",
                "crc@3000 ○  acme,crc",
                "spi@4000  acme,spi",
                "connector ·  usb-c-connector",
                "driver",
                "  ◐ 0-005d deferred",
                "    acme-touch: waiting for regulator",
                "which symbol builds this node needs --build",
                " no syntax errors",
                "o okay only  r re-read  ? help",
            ],
        );
        let c = app.cfg.colors;
        let at = |s: &str| {
            let (y, line) = all
                .lines()
                .enumerate()
                .find(|(_, l)| l.contains(s))
                .unwrap();
            let x = line[..line.find(s).unwrap()].chars().count();
            buf[(x as u16, y as u16)].fg
        };
        assert_eq!(at("◐ 0-005d"), c.warning);
        assert_eq!(at("● "), c.ok);
        assert_eq!(at("acme-touch: waiting"), c.warning);

        let mut blind = board(false);
        let all = text(
            &draw(&mut blind, 150, 41),
            ratatui::layout::Rect::new(0, 0, 150, 41),
        );
        has(
            &all,
            &[
                "touch@5d ?  acme,touch",
                "? no driver bound to 0-005d; deferred or not",
                " /sys/kernel/debug cannot be read on board: deferred probes show as ?, pins as the tree claims them",
            ],
        );

        // After a re-read in which the touch controller bound, the status line says so.
        let l = app.p.live.as_mut().unwrap();
        let was = l.snap.clone();
        (l.snap.devices[3].driver, l.snap.deferred) = (Some("acme-touch".into()), Some(Vec::new()));
        let time = l.time();
        app.reread_note(Some(was));
        assert_eq!(
            app.status,
            format!("re-read {time} · touch@5d deferred → bound")
        );
        let all = text(
            &draw(&mut app, 220, 55),
            ratatui::layout::Rect::new(0, 0, 220, 55),
        );
        has(&all, &["touch@5d ●  acme,touch"]);

        let mut z = uart4();
        press(&mut z, K::Esc);
        let all = text(
            &draw(&mut z, 150, 41),
            ratatui::layout::Rect::new(0, 0, 150, 41),
        );
        assert!(!all.contains("re-read"), "{all}");
    }
}
