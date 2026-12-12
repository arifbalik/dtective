//! The screen and the command line text as one file that needs nothing else: an HTML page or an
//! SVG picture, dark as a terminal, in the colours they are shown in.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthStr;

/// A run of equally styled text.
pub type Run = (Style, String);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Html,
    Svg,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Html => "html",
            Format::Svg => "svg",
        }
    }

    /// The lines as a file of this format.
    pub fn file(self, lines: &[Vec<Run>]) -> String {
        match self {
            Format::Html => format!(
                "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{}</title><style>\
                 body{{margin:0;background:{BG}}}pre{{margin:0;padding:{PAD}px;\
                 color:{FG};font:{SIZE}px/{LINE}px {MONO}}}</style></head><body><pre>{}</pre>\
                 </body></html>\n",
                dtective::NAME,
                pre(lines)
            ),
            Format::Svg => svg(lines),
        }
    }
}

/// A dark terminal palette for the 16 named colours, in `Color::Indexed` order.
const PALETTE: [&str; 16] = [
    "#15161e", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6",
    "#565f89", "#ff899d", "#b9f27c", "#ffc777", "#8db0ff", "#c7a9ff", "#a4daff", "#c0caf5",
];
pub const FG: &str = "#c0caf5";
pub const BG: &str = "#1a1b26";
const MONO: &str = "'JetBrainsMono Nerd Font','JetBrains Mono','DejaVu Sans Mono',monospace";
/// Font size, line height and padding in pixels; a character is 0.6 of the size wide.
const SIZE: f32 = 14.0;
const LINE: f32 = 17.0;
const PAD: f32 = 12.0;

fn rgb(c: Option<Color>, reset: &str) -> String {
    use Color::*;
    let named = [
        Black,
        Red,
        Green,
        Yellow,
        Blue,
        Magenta,
        Cyan,
        Gray,
        DarkGray,
        LightRed,
        LightGreen,
        LightYellow,
        LightBlue,
        LightMagenta,
        LightCyan,
        White,
    ];
    match c.unwrap_or(Reset) {
        Reset => reset.into(),
        Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        // The 6x6x6 colour cube, then the grey ramp.
        Indexed(i @ 16..=231) => {
            let v = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let i = i - 16;
            format!("#{:02x}{:02x}{:02x}", v(i / 36), v(i / 6 % 6), v(i % 6))
        }
        Indexed(i @ 232..) => format!("#{0:02x}{0:02x}{0:02x}", 8 + 10 * (i - 232)),
        Indexed(i) => PALETTE[usize::from(i)].into(),
        c => PALETTE[named.iter().position(|n| *n == c).unwrap_or(7)].into(),
    }
}

/// The text and background colours of `s`, swapped when reversed.
fn colours(s: Style) -> (String, String) {
    let (fg, bg) = (rgb(s.fg, FG), rgb(s.bg, BG));
    match s.add_modifier.contains(Modifier::REVERSED) {
        true => (bg, fg),
        false => (fg, bg),
    }
}

/// Bold, dim, italic and underlined, each with its CSS property and value.
const MODIFIERS: [(Modifier, &str, &str); 4] = [
    (Modifier::BOLD, "font-weight", "bold"),
    (Modifier::DIM, "opacity", ".6"),
    (Modifier::ITALIC, "font-style", "italic"),
    (Modifier::UNDERLINED, "text-decoration", "underline"),
];

/// The style as CSS, empty for the default style.
fn css(s: Style) -> String {
    let (fg, bg) = colours(s);
    let mut out = String::new();
    if fg != FG {
        out += &format!("color:{fg};");
    }
    if bg != BG {
        out += &format!("background:{bg};");
    }
    for (m, k, v) in MODIFIERS {
        if s.add_modifier.contains(m) {
            out += &format!("{k}:{v};");
        }
    }
    out
}

/// `s` with `<`, `>` and `&` escaped and the control characters other than tab dropped, as XML
/// does not allow them.
pub fn esc(s: &str) -> String {
    let s = s.replace(|c: char| c.is_control() && c != '\t', "");
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The lines as the inside of a `<pre>`: a span per styled run.
pub fn pre(lines: &[Vec<Run>]) -> String {
    let mut out = String::new();
    for l in lines {
        for (style, t) in l {
            match css(*style) {
                s if s.is_empty() => out += &esc(t),
                s => {
                    let _ = write!(out, "<span style=\"{s}\">{}</span>", esc(t));
                }
            }
        }
        out.push('\n');
    }
    out
}

/// The lines as a picture: a dark rectangle, the runs' backgrounds, then a `<text>` per line with
/// each run at its column and as wide as its cells, sized to the longest line.
fn svg(lines: &[Vec<Run>]) -> String {
    let cell = SIZE * 0.6;
    let cols = lines.iter().map(|l| l.iter().map(|r| r.1.width()).sum());
    let cols = cols.max().unwrap_or(0) as f32;
    let (w, h) = (
        cols * cell + 2.0 * PAD,
        LINE * lines.len() as f32 + 2.0 * PAD,
    );
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.0}\" height=\"{h}\" \
         viewBox=\"0 0 {w:.0} {h}\" font-family=\"{MONO}\" font-size=\"{SIZE}\">\n\
         <rect width=\"100%\" height=\"100%\" fill=\"{BG}\"/>\n"
    );
    let x = |col: usize| col as f32 * cell + PAD;
    let top = |row: usize| row as f32 * LINE + PAD;
    for (row, l) in lines.iter().enumerate() {
        let mut col = 0;
        for (style, t) in l {
            let bg = colours(*style).1;
            if bg != BG {
                let _ = writeln!(
                    out,
                    "<rect x=\"{:.1}\" y=\"{}\" width=\"{:.1}\" height=\"{LINE}\" fill=\"{bg}\"/>",
                    x(col),
                    top(row),
                    t.width() as f32 * cell
                );
            }
            col += t.width();
        }
    }
    for (row, l) in lines.iter().enumerate() {
        if l.iter().all(|r| r.1.trim().is_empty()) {
            continue;
        }
        // The baseline, as a terminal sets it in the line.
        let y = top(row) + SIZE * 0.8 + LINE / 2.0 - SIZE / 2.0;
        let _ = write!(
            out,
            "<text y=\"{y:.1}\" fill=\"{FG}\" xml:space=\"preserve\">"
        );
        let mut col = 0;
        for (style, t) in l {
            let (x, len) = (x(col), t.width() as f32 * cell);
            let _ = write!(out, "<tspan x=\"{x:.1}\" textLength=\"{len:.1}\"");
            let fg = colours(*style).0;
            if fg != FG {
                let _ = write!(out, " fill=\"{fg}\"");
            }
            for (m, k, v) in MODIFIERS {
                if style.add_modifier.contains(m) {
                    // librsvg takes no `opacity` on a tspan.
                    let k = if m == Modifier::DIM {
                        "fill-opacity"
                    } else {
                        k
                    };
                    let _ = write!(out, " {k}=\"{v}\"");
                }
            }
            let _ = write!(out, ">{}</tspan>", esc(t));
            col += t.width();
        }
        out += "</text>\n";
    }
    out + "</svg>\n"
}

/// The buffer as lines of runs, one per run of cells that look the same.
pub fn screen(buf: &Buffer) -> Vec<Vec<Run>> {
    let a = buf.area;
    let line = |y| {
        let mut runs: Vec<Run> = Vec::new();
        let mut x = 0;
        while x < a.width {
            let c = &buf[(a.x + x, a.y + y)];
            let style = c.style();
            match runs.last_mut() {
                Some(r) if css(r.0) == css(style) => r.1.push_str(c.symbol()),
                _ => runs.push((style, c.symbol().into())),
            }
            // A wide character covers the cells after it.
            x += c.symbol().width().max(1) as u16;
        }
        runs
    };
    (0..a.height).map(line).collect()
}

/// Text with the ANSI colours that the command line prints, as lines of runs, a new run at each
/// colour code. Other escape sequences, OSC 8 links among them, are dropped.
pub fn ansi(text: &str) -> Vec<Vec<Run>> {
    let code = regex::Regex::new(
        r"\x1b\[([\d;]*)m|\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[ -/]*[0-~])",
    )
    .expect("valid regex");
    let mut style = Style::default();
    let mut lines = Vec::new();
    for l in text.lines() {
        let mut runs: Vec<Run> = Vec::new();
        let mut push = |t: &str, style| {
            if !t.is_empty() {
                runs.push((style, t.into()));
            }
        };
        let mut at = 0;
        for c in code.captures_iter(l) {
            let whole = c.get(0).expect("a match");
            push(&l[at..whole.start()], style);
            at = whole.end();
            if let Some(p) = c.get(1) {
                style = sgr(style, p.as_str());
            }
        }
        push(&l[at..], style);
        lines.push(runs);
    }
    lines
}

/// `s` changed by the parameters of an SGR code.
fn sgr(mut s: Style, params: &str) -> Style {
    let mut p = params.split(';').map(|n| n.parse::<u8>().unwrap_or(0));
    while let Some(n) = p.next() {
        let m = match n {
            0 => {
                s = Style::default();
                continue;
            }
            1 => Modifier::BOLD,
            2 => Modifier::DIM,
            3 => Modifier::ITALIC,
            4 => Modifier::UNDERLINED,
            7 => Modifier::REVERSED,
            38 | 48 => {
                let c = match p.next() {
                    Some(5) => p.next().map(Color::Indexed),
                    Some(2) => Some(Color::Rgb(
                        p.next().unwrap_or(0),
                        p.next().unwrap_or(0),
                        p.next().unwrap_or(0),
                    )),
                    _ => None,
                };
                match n {
                    38 => s.fg = c,
                    _ => s.bg = c,
                }
                continue;
            }
            39 => {
                s.fg = None;
                continue;
            }
            49 => {
                s.bg = None;
                continue;
            }
            _ => continue,
        };
        s = s.add_modifier(m);
    }
    s
}

/// `text` written into `stem.ext`, or `stem-1.ext`, `stem-2.ext` and so on when that file is
/// there; the file it went into.
pub fn save(stem: &Path, ext: &str, text: &str) -> io::Result<PathBuf> {
    let mut n = 0;
    loop {
        let mut name = stem.as_os_str().to_owned();
        if n > 0 {
            name.push(format!("-{n}"));
        }
        name.push(format!(".{ext}"));
        match File::create_new(&name) {
            Ok(mut f) => return f.write_all(text.as_bytes()).map(|()| name.into()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn line(runs: &[(Style, &str)]) -> Vec<Run> {
        runs.iter().map(|(s, t)| (*s, t.to_string())).collect()
    }

    /// `<`, `>` and `&` escaped, a styled run as a span, an empty line as an empty line.
    #[test]
    fn html_escapes_and_styles() {
        let red = Style::new().red().bold();
        let lines = [line(&[(red, "<&uart4>"), (Style::new(), " a & b")]), vec![]];
        assert_eq!(
            pre(&lines),
            "<span style=\"color:#f7768e;font-weight:bold;\">&lt;&amp;uart4&gt;</span> a &amp; b\n\n"
        );
        let page = Format::Html.file(&lines);
        assert!(
            page.starts_with("<!DOCTYPE html>") && page.contains("<pre><span"),
            "{page}"
        );
    }

    /// The colours of ANSI text, as `Ink` prints it; a link is left out, its text kept.
    #[test]
    fn ansi_runs() {
        let text = "\x1b[38;5;1m\x1b[1mred\x1b[0m plain \x1b]8;;file:///a.dts\x1b\\a.dts:3\x1b]8;;\x1b\\\n\n";
        let lines = ansi(text);
        assert_eq!(lines.len(), 2);
        let (s, t) = &lines[0][0];
        assert_eq!((s.fg, t.as_str()), (Some(Color::Indexed(1)), "red"));
        assert!(s.add_modifier.contains(Modifier::BOLD));
        assert_eq!(lines[0][1], (Style::default(), " plain ".into()));
        assert!(
            pre(&lines).ends_with(" plain a.dts:3\n\n"),
            "{}",
            pre(&lines)
        );
        assert!(lines[1].is_empty());
    }

    /// Escape sequences and control characters from a file's text, as a comment in a problem's
    /// excerpt brings them: none reaches the page or the picture, and the text around them stays.
    #[test]
    fn hostile_text() {
        let text = "a\x1b]8;;javascript:alert(1)\x07b\x1b]8;;\x1b\\ \x07\x0c\x1b[2J\x1b[?25l\x1b(B\x1b7c\x1b]0;t\x1b";
        let lines = ansi(text);
        let all: String = lines[0].iter().map(|r| r.1.as_str()).collect();
        assert_eq!(esc(&all), "ab c");
        for f in [Format::Html, Format::Svg] {
            let out = f.file(&lines);
            assert!(!out.contains("<a") && !out.contains("javascript"), "{out}");
            assert!(
                !out.contains(|c: char| c.is_control() && c != '\n'),
                "{out:?}"
            );
        }
    }

    /// The 256 colours: the named 16, the 6x6x6 cube and the grey ramp.
    #[test]
    fn indexed_colours() {
        let rgb = |i| rgb(Some(Color::Indexed(i)), FG);
        for (i, want) in [
            (1, "#f7768e"),
            (16, "#000000"),
            (110, "#87afd7"),
            (196, "#ff0000"),
            (231, "#ffffff"),
            (232, "#080808"),
            (255, "#eeeeee"),
        ] {
            assert_eq!(rgb(i), want, "{i}");
        }
    }

    /// As wide as the longest line, as tall as the lines, a background under its run, the text
    /// escaped.
    #[test]
    fn svg_size_and_runs() {
        let lines = [
            line(&[
                (Style::new().on_blue(), "ab"),
                (Style::new().green(), "<c>"),
            ]),
            vec![],
            line(&[(Style::new(), "0123456789")]),
        ];
        let svg = Format::Svg.file(&lines);
        assert!(
            svg.starts_with("<svg ") && svg.ends_with("</svg>\n"),
            "{svg}"
        );
        // 10 columns of 8.4 and 3 lines of 17, with 12 around.
        assert!(svg.contains("width=\"108\" height=\"75\""), "{svg}");
        assert!(
            svg.contains(
                "<rect x=\"12.0\" y=\"12\" width=\"16.8\" height=\"17\" fill=\"#7aa2f7\"/>"
            )
        );
        assert!(
            svg.contains(
                "<tspan x=\"28.8\" textLength=\"25.2\" fill=\"#9ece6a\">&lt;c&gt;</tspan>"
            ),
            "{svg}"
        );
        assert_eq!(svg.matches("<text").count(), 2);
        // A wide character takes two cells, dim text is faint.
        let svg = Format::Svg.file(&[line(&[(Style::new().dim(), "日本語abc")])]);
        assert!(
            svg.contains("textLength=\"75.6\" fill-opacity=\".6\">"),
            "{svg}"
        );
    }

    /// Past what 16 bits hold: 4000 lines of 17 and 12 around, the last at its row.
    #[test]
    fn svg_long() {
        let lines = vec![line(&[(Style::new(), "x")]); 4000];
        let svg = Format::Svg.file(&lines);
        assert!(svg.contains(" height=\"68024\" "), "{}", &svg[..300]);
        assert!(svg.contains("<text y=\"68007.7\""));
    }

    /// A file that is there is kept: the next goes into `-1`.
    #[test]
    fn save_keeps_files() {
        let dir =
            std::env::temp_dir().join(format!("{}-save-{}", dtective::NAME, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("x");
        assert_eq!(save(&stem, "svg", "a").unwrap(), dir.join("x.svg"));
        assert_eq!(save(&stem, "svg", "b").unwrap(), dir.join("x-1.svg"));
        assert_eq!(std::fs::read_to_string(dir.join("x.svg")).unwrap(), "a");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
