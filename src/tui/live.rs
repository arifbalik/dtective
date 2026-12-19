//! A live tree in the explorer: the snapshot's time in the title, `r` reading it again, the
//! state mark after each node's name and the `driver` section of Context.

use dtective::live::{self, Mark, Seen};
use dtective::project::Tree;
use dtective::source::Node;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};

use super::App;
use crate::tui::config::Colors;

/// The mark of a state and its colour.
fn mark(c: &Colors, m: Mark) -> Span<'static> {
    match m {
        Mark::Bound => "●".fg(c.ok),
        Mark::NoDriver => "○".fg(c.warning),
        Mark::Deferred => "◐".fg(c.warning),
        Mark::NoDevice => "·".fg(c.muted),
        Mark::Unknown => "?".fg(c.muted),
    }
}

/// The `driver` section's lines, under its title.
pub(super) fn driver_lines(c: &Colors, seen: &[Seen]) -> Vec<Line<'static>> {
    let mut out = vec![super::dim(c, "driver")];
    for s in seen {
        let device = s.device.clone().unwrap_or_default();
        let what = match s.state {
            Mark::Bound => format!("{} bound to {device}", s.driver.as_deref().unwrap_or("")),
            Mark::NoDriver => format!("{device} has no driver"),
            Mark::Deferred => format!("{device} deferred"),
            Mark::NoDevice => {
                out.push(super::dim(c, "  · no device"));
                continue;
            }
            Mark::Unknown => format!("{device} has no driver; deferred or not is unknown"),
        };
        out.push(Line::from(vec![
            "  ".into(),
            mark(c, s.state),
            format!(" {what}").into(),
        ]));
        if let Some(r) = &s.reason {
            out.push(Line::from(format!("    {r}").fg(c.warning)));
        }
    }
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

    /// The status line's own line on a live tree whose deferred probes cannot be told.
    pub(super) fn live_note(&self) -> Option<String> {
        let l = self.p.live.as_ref().filter(|l| l.snap.deferred.is_none())?;
        let on = l.host().map(|h| format!(" on {h}")).unwrap_or_default();
        Some(format!(
            "/sys/kernel/debug/devices_deferred cannot be read{on}: deferred probes show as ?"
        ))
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

    use dtective::live::{Deferred, Device, Live, Snapshot};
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
        };
        let source = "ssh:root@board".into();
        p.live = Some(Live {
            source,
            snap,
            labels: Default::default(),
            build: None,
        });
        let mut app = App::with(p, Config::default());
        let n = app.p.merged.find_path("/soc/i2c@2000/touch@5d").unwrap();
        let at = app.p.merged.path_at(n.row);
        app.reveal(at);
        app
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
                "? 0-005d has no driver; deferred or not is",
                " /sys/kernel/debug/devices_deferred cannot be read on board: deferred probes show as ?",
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
