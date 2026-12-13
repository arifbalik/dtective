//! The explorer's part of the config file and its defaults; the model reads only `[zephyr]`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use dtective::config::Zephyr;
use dtective::kind::Family;
use dtective::source::Class;
use ratatui::style::Color;
use serde::Deserialize;

/// Everything the config file sets.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub layout: Layout,
    pub origin_comments: OriginComments,
    /// The command that opens a file at a line, with `{file}` and `{line}`; None: `$VISUAL`, `$EDITOR`.
    pub editor: Option<String>,
    pub colors: Colors,
    pub zephyr: Zephyr,
    /// The actions' keys the file changes.
    pub keys: super::palette::Keys,
    /// The file this was read from, where [`Config::save_view`] writes; None for defaults in tests.
    #[serde(skip)]
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    pub nodes: NodeView,
    /// The Nodes view leaves out nodes whose status is not okay.
    pub nodes_enabled_only: bool,
    /// The Nodes view shows only nodes that become a device in the build.
    pub nodes_devices_only: bool,
    /// The Nodes view shows only nodes with a problem.
    pub nodes_problems_only: bool,
    pub blocks: Vec<Block>,
    pub nodes_width: Percent,
    pub text_width: Percent,
}

/// How the Nodes block shows the nodes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeView {
    /// The node tree.
    #[default]
    Tree,
    /// The nodes by family and kind.
    Kind,
    /// Memory map, buses, pins and roles.
    Board,
}

/// The Nodes block's filters, in every view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Filters {
    /// Only nodes with status okay.
    pub okay: bool,
    /// Only nodes that become a device in the build.
    pub devices: bool,
    /// Only nodes with a problem.
    pub problems: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    Nodes,
    /// Each file's text that writes the node, and the merged tree.
    Sources,
    /// The binding and the files that build the node.
    Files,
    Kconfig,
    Context,
}

/// A size in percent, 1 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u8")]
pub struct Percent(pub u8);

impl TryFrom<u8> for Percent {
    type Error = &'static str;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1..=100 => Ok(Self(v)),
            _ => Err("a percent from 1 to 100"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginComments {
    #[default]
    Full,
    Short,
    Hidden,
}

/// The colour of each role, one meaning per colour in every block: a foreground per [`Class`],
/// which the other blocks use for the same things, four more roles, a colour per node family
/// and two backgrounds; all from a built-in palette but those the file sets.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub palette: Palette,
    pub comment: Color,
    pub directive: Color,
    pub node: Color,
    pub label: Color,
    pub property: Color,
    pub string: Color,
    pub number: Color,
    /// References, and the links that lead to a node in every block.
    pub reference: Color,
    pub punctuation: Color,
    /// Errors, in the text and in every block.
    pub error: Color,
    pub warning: Color,
    /// What is set, built or ready: `y`, a match, a built driver.
    pub ok: Color,
    /// Secondary text: notes, places, separators, the keys' words.
    pub muted: Color,
    /// The interface: keys, the focused border, the find and palette prompts, the view picked.
    pub accent: Color,
    /// The node families: a node's name in every block, its labels and the references to it.
    pub memory: Color,
    pub communication: Color,
    pub sensors: Color,
    pub timing: Color,
    pub gpio: Color,
    pub system: Color,
    pub display: Color,
    /// Board-local: the board's or application's own bindings.
    pub local: Color,
    pub other: Color,
    /// The background of the property under the text cursor.
    pub highlight: Color,
    /// The background of the merged node, which the build generated, in the Sources block.
    pub generated: Color,
}

/// A built-in set of colours, picked by `[colors] palette`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Palette {
    /// The 16 named colours, so that the terminal theme decides.
    #[default]
    Terminal,
    Quiet,
    Contrast,
}

/// The roles each palette changes from `terminal`, read as `[colors]` lines are.
const PALETTES: &str = r##"
[terminal]

# Blue for nodes, red and yellow for problems, the rest grey or plain.
[quiet]
directive = "darkgray"
property = "reset"
string = "gray"
number = "reset"
ok = "reset"
accent = "blue"
memory = "blue"
communication = "blue"
sensors = "blue"
timing = "blue"
gpio = "blue"
system = "blue"
display = "blue"
other = "blue"

# The light colours and white, the strongest a dark terminal shows.
[contrast]
comment = "gray"
directive = "lightmagenta"
node = "lightblue"
label = "lightblue"
property = "lightcyan"
string = "lightgreen"
number = "lightmagenta"
reference = "lightblue"
punctuation = "white"
error = "lightred"
warning = "lightyellow"
ok = "lightgreen"
muted = "gray"
accent = "lightcyan"
memory = "lightyellow"
communication = "lightcyan"
sensors = "lightgreen"
timing = "lightmagenta"
gpio = "white"
system = "lightblue"
display = "magenta"
other = "gray"
"##;

impl Palette {
    pub const ALL: [Self; 3] = [Self::Terminal, Self::Quiet, Self::Contrast];

    pub fn name(self) -> String {
        format!("{self:?}").to_lowercase()
    }
}

/// Palette `p` with the `[colors]` lines of the config `file` over it.
fn colors(file: &str, p: Palette) -> anyhow::Result<Colors> {
    let table = |t: &mut toml::Table, k: &str| t.remove(k).map(toml::Value::try_into).transpose();
    let mut t: toml::Table = table(&mut toml::from_str(PALETTES)?, &p.name())?.unwrap_or_default();
    t.extend(table(&mut toml::from_str(file)?, "colors")?.unwrap_or_default());
    t.insert("palette".into(), p.name().into());
    Ok(t.try_into()?)
}

impl Default for Layout {
    fn default() -> Self {
        use Block::*;
        Self {
            nodes: NodeView::default(),
            nodes_enabled_only: false,
            nodes_devices_only: false,
            nodes_problems_only: false,
            blocks: vec![Nodes, Sources, Files, Kconfig, Context],
            nodes_width: Percent(26),
            text_width: Percent(41),
        }
    }
}

impl Layout {
    /// The Nodes filters this sets.
    pub fn filters(&self) -> Filters {
        Filters {
            okay: self.nodes_enabled_only,
            devices: self.nodes_devices_only,
            problems: self.nodes_problems_only,
        }
    }
}

impl Default for Colors {
    fn default() -> Self {
        use Color::*;
        Self {
            palette: Palette::Terminal,
            comment: DarkGray,
            directive: Magenta,
            node: Blue,
            label: Blue,
            property: Cyan,
            string: Green,
            number: Magenta,
            reference: Blue,
            punctuation: Reset,
            error: Red,
            warning: Yellow,
            ok: Green,
            muted: DarkGray,
            accent: Cyan,
            memory: Yellow,
            communication: Cyan,
            sensors: Green,
            timing: Magenta,
            gpio: LightCyan,
            system: Blue,
            display: LightMagenta,
            local: Reset,
            other: Gray,
            highlight: Reset,
            generated: Reset,
        }
    }
}

impl Colors {
    pub fn get(&self, class: Class) -> Color {
        match class {
            Class::Comment => self.comment,
            Class::Directive => self.directive,
            Class::Node => self.node,
            Class::Label => self.label,
            Class::Property => self.property,
            Class::String => self.string,
            Class::Number => self.number,
            Class::Reference => self.reference,
            Class::Punctuation => self.punctuation,
            Class::Error => self.error,
        }
    }

    /// The colour of a node of family `f`, else of a node without one.
    pub fn family(&self, f: Option<Family>) -> Color {
        match f {
            None => self.node,
            Some(Family::Memory) => self.memory,
            Some(Family::Communication) => self.communication,
            Some(Family::Sensors) => self.sensors,
            Some(Family::Timing) => self.timing,
            Some(Family::Gpio) => self.gpio,
            Some(Family::System) => self.system,
            Some(Family::Display) => self.display,
            Some(Family::Local) => self.local,
            Some(Family::Other) => self.other,
        }
    }
}

impl Config {
    /// Reads `path`; a missing file gives the defaults, a missing entry its default.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let at = || dtective::slashed(path);
        let t = dtective::config::read(path)?;
        let mut cfg: Self = toml::from_str(&t).with_context(at)?;
        cfg.colors = colors(&t, cfg.colors.palette).with_context(at)?;
        cfg.path = Some(path.to_path_buf());
        Ok(cfg)
    }

    /// The text of the file this was read from; empty when there is none.
    fn text(&self) -> anyhow::Result<String> {
        self.path
            .as_deref()
            .map_or(Ok(String::new()), dtective::config::read)
    }

    /// `edit` done on the file this was read from, keeping its other entries and comments;
    /// creates the file when there is none.
    fn save(&self, edit: impl FnOnce(&mut toml_edit::DocumentMut)) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let at = || dtective::slashed(path);
        let mut doc: toml_edit::DocumentMut = self.text()?.parse().with_context(at)?;
        edit(&mut doc);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(at)?;
        }
        fs::write(path, doc.to_string()).with_context(at)
    }

    /// Writes the Nodes view with its filters into the file this was read from.
    pub fn save_view(&self, nodes: NodeView, f: Filters) -> anyhow::Result<()> {
        self.save(|doc| {
            doc["layout"]["nodes"] = toml_edit::value(format!("{nodes:?}").to_lowercase());
            doc["layout"]["nodes_enabled_only"] = toml_edit::value(f.okay);
            doc["layout"]["nodes_devices_only"] = toml_edit::value(f.devices);
            doc["layout"]["nodes_problems_only"] = toml_edit::value(f.problems);
        })
    }

    /// Palette `p` in use, with the file's own colour lines over it, and written into the file.
    pub fn save_palette(&mut self, p: Palette) -> anyhow::Result<()> {
        self.colors = colors(&self.text()?, p)?;
        self.save(|doc| doc["colors"]["palette"] = toml_edit::value(p.name()))
    }

    /// [`Config::load`] on the file [`dtective::config::path`] names; defaults when there is no
    /// home directory.
    pub fn load_default() -> anyhow::Result<Self> {
        dtective::config::path().map_or_else(|| Ok(Self::default()), |p| Self::load(&p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(text)
    }

    #[test]
    fn no_file_gives_defaults() {
        let path = Path::new("/nonexistent/config.toml");
        let c = Config::load(path).unwrap();
        assert_eq!(c.path.as_deref(), Some(path));
        assert_eq!(Config { path: None, ..c }, Config::default());
    }

    /// The full example in docs/configuration.md holds every entry at its default.
    #[test]
    fn example_parses_to_the_defaults() {
        let doc = include_str!("../../docs/configuration.md");
        let example = doc.split("```toml\n").nth(1).unwrap().split("```").next();
        assert_eq!(parse(example.unwrap()).unwrap(), Config::default());
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = parse("[layout]\nnodes = \"board\"\n[zephyr]\nbase = \"/z\"\n").unwrap();
        assert_eq!(c.layout.nodes, NodeView::Board);
        assert_eq!(c.layout.blocks, Layout::default().blocks);
        assert_eq!(c.zephyr.base.as_deref(), Some(Path::new("/z")));
        assert_eq!(c.colors, Colors::default());
        let c = parse("editor = \"zeditor {file}:{line}\"\n").unwrap();
        assert_eq!(c.editor.as_deref(), Some("zeditor {file}:{line}"));
    }

    #[test]
    fn bad_value_reported_with_line() {
        let e = parse("[layout]\nnodes = \"tree\"\nnodes_width = 150\n").unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("line 3, column 15"), "{msg}");
        let msg = parse("\norigin_comments = \"long\"\n")
            .unwrap_err()
            .to_string();
        assert!(msg.contains("line 2"), "{msg}");
    }

    #[test]
    fn unknown_key_reported_with_line() {
        let msg = parse("[zephyr]\nbase = \"/z\"\nspeed = 1\n")
            .unwrap_err()
            .to_string();
        assert!(msg.contains("line 3") && msg.contains("speed"), "{msg}");
    }

    #[test]
    fn colors_by_name_and_hex() {
        let c =
            parse("[colors]\nlabel = \"lightred\"\nstring = \"#00ff80\"\nok = \"208\"\n").unwrap();
        assert_eq!(c.colors.get(Class::Label), Color::LightRed);
        assert_eq!(c.colors.get(Class::String), Color::Rgb(0, 0xff, 0x80));
        assert_eq!(c.colors.ok, Color::Indexed(208));
        assert_eq!(c.colors.get(Class::Comment), Color::DarkGray);
        assert!(parse("[colors]\nnode = \"#12\"\n").is_err());
    }

    /// Each palette under the file's own colour lines; saving one keeps those lines.
    #[test]
    fn palettes_under_the_file() {
        for p in Palette::ALL {
            assert_eq!(colors("", p).unwrap().palette, p);
        }
        assert_eq!(colors("", Palette::Terminal).unwrap(), Colors::default());
        let file = "[colors]\npalette = \"quiet\"\nproperty = \"red\"\n";
        let c = parse(file).unwrap().colors;
        assert_eq!((c.palette, c.string), (Palette::Quiet, Color::Green));
        let c = colors(file, c.palette).unwrap();
        assert_eq!((c.property, c.string), (Color::Red, Color::Gray));
        assert!(parse("[colors]\npalette = \"loud\"\n").is_err());

        let dir =
            std::env::temp_dir().join(format!("{}-pal-{}", dtective::NAME, std::process::id()));
        let path = dir.join("config.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, file).unwrap();
        let mut cfg = Config::load(&path).unwrap();
        assert_eq!(
            (cfg.colors.property, cfg.colors.string),
            (Color::Red, Color::Gray)
        );
        cfg.save_palette(Palette::Contrast).unwrap();
        assert_eq!(cfg.colors.string, Color::LightGreen);
        assert_eq!(Config::load(&path).unwrap().colors, cfg.colors);
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("property = \"red\"")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_view_keeps_the_rest_of_the_file() {
        let dir =
            std::env::temp_dir().join(format!("{}-cfg-{}", dtective::NAME, std::process::id()));
        let path = dir.join("sub").join("config.toml");
        let cfg = Config {
            path: Some(path.clone()),
            ..Config::default()
        };
        // No file yet: created with just the layout entries.
        let on = Filters {
            okay: true,
            problems: true,
            ..Filters::default()
        };
        cfg.save_view(NodeView::Kind, on).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.layout.nodes, NodeView::Kind);
        assert_eq!(loaded.layout.filters(), on);
        // An existing file keeps its comments and other entries.
        fs::write(
            &path,
            "# mine\neditor = \"zeditor {file}:{line}\"\n[layout]\nnodes_width = 30 # wide\n",
        )
        .unwrap();
        cfg.save_view(NodeView::Tree, Filters::default()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# mine") && text.contains("nodes_width = 30 # wide"),
            "{text}"
        );
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.layout.nodes, NodeView::Tree);
        assert_eq!(loaded.layout.filters(), Filters::default());
        assert_eq!(loaded.editor.as_deref(), Some("zeditor {file}:{line}"));
        // Defaults with no file behind them write nothing.
        let none = Filters::default();
        Config::default().save_view(NodeView::Tree, none).unwrap();
        cfg.save_view(NodeView::Board, none).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("nodes = \"board\"")
        );
        assert_eq!(Config::load(&path).unwrap().layout.nodes, NodeView::Board);
        fs::remove_dir_all(&dir).unwrap();
    }
}
