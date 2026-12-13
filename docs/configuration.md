# Configuration

dtective reads one optional TOML file, and this page lists every entry in it. A missing file or entry keeps the
default. An unknown entry or a bad value stops the TUI with the file and line of the error. The commands, such as
`problems` in CI, read only `[zephyr]` and stop only on an error there.

## Example

This file holds every entry at its default. Copy it and change what you need:

```toml
# Every entry is optional; a missing one keeps the default shown here.

# Origin comments in the merged node of the Sources block: full | short | hidden
origin_comments = "full"

# The command `e` runs to open a file at a line; {file} and {line} are filled in.
# Unset: $VISUAL or $EDITOR, with the line in that editor's form (see the table below).
# editor = "zeditor {file}:{line}"

[layout]
# The Nodes block's view: tree | kind | board
nodes = "tree"
# Filters on that view: only nodes with status okay, only nodes that become a device in the
# build, only nodes with a problem; a disabled parent of a shown node stays, dim
nodes_enabled_only = false
nodes_devices_only = false
nodes_problems_only = false
# Blocks shown, any of: nodes, sources, files, kconfig, context
blocks = ["nodes", "sources", "files", "kconfig", "context"]
# Widths in percent of the screen (1 to 100), in a terminal over 100 columns wide
nodes_width = 26   # the Nodes block
text_width = 41    # the Sources block

# Colours per role, the same in every block: a terminal colour name (black, red,
# green, yellow, blue, magenta, cyan, gray, darkgray, lightred, lightgreen,
# lightyellow, lightblue, lightmagenta, lightcyan, white, reset), an index "0"
# to "255" or "#rrggbb". The named colours follow the terminal theme.
[colors]
# The built-in palette under the entries below: terminal | quiet | contrast
palette = "terminal"
comment = "darkgray"
directive = "magenta"
node = "blue"
label = "blue"
property = "cyan"
string = "green"
number = "magenta"
reference = "blue"
punctuation = "reset"
error = "red"
warning = "yellow"
ok = "green"
muted = "darkgray"
accent = "cyan"
# Node families: a node's colour in every block
memory = "yellow"
communication = "cyan"
sensors = "green"
timing = "magenta"
gpio = "lightcyan"
system = "blue"
display = "lightmagenta"
local = "reset"
other = "gray"
# Behind the property under the text cursor, which is bold, in the Sources and Files blocks.
# "reset" leaves the background as it is.
highlight = "reset"
# Behind the merged node from zephyr.dts in the Sources block. "reset" keeps the terminal's own
# background, so a see-through terminal stays see-through; a "#rrggbb" tints the node instead.
generated = "reset"

# Keys per action, named as the ? help names it, case ignored. Every action not listed
# keeps its keys; see the [keys] section below for how keys are written.
[keys]
# "open in editor" = ["e", "Ctrl-E"]
# find = ["/", "Ctrl-F"]

[zephyr]
# base = "/path/to/zephyrproject/zephyr"   # unset: from the build directory
# workspace = "/path/to/zephyrproject"     # unset: found from the build directory
```

## Where the file lives

| OS | Path |
|----|------|
| Linux, macOS | `$XDG_CONFIG_HOME/dtective/config.toml`, which is `~/.config/dtective/config.toml` by default |
| Windows | `%APPDATA%\dtective\config.toml` |

macOS uses the XDG path too, and without a home directory dtective runs on the defaults.

## Top-level entries

| Entry | Type | Default | Meaning |
|-------|------|---------|---------|
| `origin_comments` | string | `"full"` | Origin comments in the merged node of the Sources block: `full`, `short` (file name only) or `hidden`. |
| `editor` | string | unset | The command `e` runs to open a file at a line, such as `"zeditor {file}:{line}"`. |

### The editor command

The command is split at spaces, and `{file}` and `{line}` in it are replaced by the file and its 1-based line.

When `editor` is unset, dtective runs `$VISUAL` or `$EDITOR` with the line in that editor's form:

| Editor | Form |
|--------|------|
| VS Code and its forks | `-g <file>:<line>` |
| Zed, Sublime Text, Helix | `<file>:<line>` |
| Any other | `+<line> <file>` |

A terminal editor such as `vim` has the terminal until it returns. A graphical editor returns at once, and dtective
reads the file again each time it changes on disk.

## `[layout]`

The layout follows the terminal's width, see [usage.md](usage.md#screen-layout). These entries set what it holds.

| Entry | Type | Default | Meaning |
|-------|------|---------|---------|
| `nodes` | string | `"tree"` | The view of the Nodes block at start: `tree`, `kind` or `board`. `v` in the Nodes block writes it. |
| `nodes_enabled_only` | boolean | `false` | The Nodes view shows only nodes with status okay, their disabled parents dim. `o` in the Nodes block writes it. |
| `nodes_devices_only` | boolean | `false` | The Nodes view shows only nodes that become a device in the build. `d` in the Nodes block writes it. |
| `nodes_problems_only` | boolean | `false` | The Nodes view shows only nodes with a problem. `!` in the Nodes block writes it. |
| `blocks` | list of strings | all five | Blocks shown, any of `nodes`, `sources`, `files`, `kconfig`, `context`. |
| `nodes_width` | integer, 1 to 100 | `26` | Width of the Nodes block in percent of the screen, in a terminal over 100 columns wide. |
| `text_width` | integer, 1 to 100 | `41` | Width of the Sources block in percent of the screen, in a terminal over 100 columns wide. |

## `[colors]`

Each entry is the colour of one role, and a role means the same thing in every block: an error has the `error` colour
wherever it shows. The Sources block colours its text by syntax with the roles `comment` to `punctuation`.

A node has the colour of its family, `memory` to `other`, wherever dtective names it: its row in Nodes, its name and
labels in Sources, and the references and links to it. A node without a family has the `node` colour. A family colour
may equal a syntax colour, and where the word stands tells the two apart.

### Palettes

`palette` picks a built-in palette, and every other entry in the file goes over it.

| Palette | Look |
|---------|------|
| `terminal` | The default. It uses the terminal's 16 named colours, so it follows the terminal theme. |
| `quiet` | Blue for nodes, red and yellow for problems, and the rest in grey or in the plain text colour. |
| `contrast` | The light colours and white, the strongest a dark terminal shows. |

<table>
<tr>
<td align="center"><img src="media/palette-terminal.png" alt="The terminal palette"><br>terminal</td>
<td align="center"><img src="media/palette-quiet.png" alt="The quiet palette"><br>quiet</td>
<td align="center"><img src="media/palette-contrast.png" alt="The contrast palette"><br>contrast</td>
</tr>
</table>

`c`, or Next colour palette in the command palette, switches to the next palette and writes it into the file as
`palette`, keeping the file's other entries.

### Value formats

A value is one of these:

| Format | Example | Notes |
|--------|---------|-------|
| Colour name | `"cyan"` | Follows the terminal theme. |
| Colour index | `"208"` | A number from `"0"` to `"255"`, in quotes. |
| Hex colour | `"#e0af68"` | Written as `"#rrggbb"`. |

The names are `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `gray`, `darkgray`, `lightred`,
`lightgreen`, `lightyellow`, `lightblue`, `lightmagenta`, `lightcyan`, `white` and `reset`. `reset` is the terminal's
own text colour.

`highlight` and `generated` are backgrounds. Their default, `reset`, paints no background, so a see-through or blurred
terminal background shows behind every block.

These lines start from the quiet palette and recolour the memory nodes and the keys in every block:

```toml
[colors]
palette = "quiet"
memory = "#e0af68"
accent = "208"
```

### Roles

| Entry | Default | Colours |
|-------|---------|---------|
| `palette` | `"terminal"` | The built-in palette under the other entries: `terminal`, `quiet` or `contrast`. |
| `comment` | `"darkgray"` | Comments, including origin comments. |
| `directive` | `"magenta"` | Directives such as `/dts-v1/` and `/delete-node/`, and the symbol in a decoded build error. |
| `node` | `"blue"` | Nodes without a family, in every block. |
| `label` | `"blue"` | Labels that name no node of the merged tree. |
| `property` | `"cyan"` | Property names. |
| `string` | `"green"` | String values. |
| `number` | `"magenta"` | Numbers. |
| `reference` | `"blue"` | References that lead to no node, and the links to Kconfig symbols, which are underlined. |
| `punctuation` | `"reset"` | Braces, brackets, semicolons and the like. |
| `error` | `"red"` | Text the parser cannot read, and errors in every block: problems, pin conflicts, a driver that is not built. |
| `warning` | `"yellow"` | Warnings, a driver built for a disabled node, and sources newer than the build. |
| `ok` | `"green"` | What is set, built or found: `y` in Kconfig, a built driver, a passed check, a property a file adds. |
| `muted` | `"darkgray"` | Secondary text: notes, places and paths, separators, line numbers, what a key does. |
| `accent` | `"cyan"` | The interface: keys, the focused border, the find and palette prompts, the view or tab in use. |
| `memory` | `"yellow"` | Nodes of the Memory family: memory regions, partitions, flash and memory controllers. |
| `communication` | `"cyan"` | Nodes of the Communication family: serial ports, buses, network and USB. |
| `sensors` | `"green"` | Nodes of the Sensors and input family: sensors, input devices, ADCs and DACs. |
| `timing` | `"magenta"` | Nodes of the Timing family: clocks, timers, counters and watchdogs. |
| `gpio` | `"lightcyan"` | Nodes of the GPIO and pins family: GPIO controllers, pin control and LEDs. |
| `system` | `"blue"` | Nodes of the System family: interrupt controllers, DMA, power, CPUs and the like. |
| `display` | `"lightmagenta"` | Nodes of the Display and video family. |
| `local` | `"reset"` | Nodes of the Board-local family, whose binding sits in the board's or application's own `dts/bindings`. `reset` is the plain text colour. |
| `other` | `"gray"` | Nodes whose kind is in no family. |
| `highlight` | `"reset"` | The background of the property under the text cursor, which is bold, in the Sources and Files blocks. `reset` adds no background. |
| `generated` | `"reset"` | The background of the merged node in the Sources block, which the build generated. `reset` keeps the terminal's own background, so a see-through terminal stays see-through. A `"#rrggbb"` a little lighter or darker than the background tints the node instead; `black` is often the background colour itself. |

## `[keys]`

Each entry gives an action other keys. The entry's name is the action's name as the `?` help and the command palette
show it, such as `find` or `"open in editor"`. Case does not matter, and a name with a space or a colon needs quotes.
dtective keeps these names from release to release.

The value is one key, a list of keys, or `[]` to leave the action to the command palette. Each key is written as the
help prints it, and a string may hold several keys separated by spaces, so `quit = "q Ctrl-Q"` works too:

| Key | Written as |
|-----|------------|
| A character | `"o"`, `"O"`, `"/"`, `"!"`. Case matters here: `"O"` is Shift and o. |
| Ctrl and a character | `"Ctrl-F"`, or `"ctrl-f"`. |
| A named key | `"Tab"`, `"Shift-Tab"`, `"Bksp"`, `"Shift-Bksp"`, `"Alt-Left"` or `"Alt-Right"`. |

The keys an entry gives replace the action's own, and an action the table leaves out keeps its keys. The help, the
footer and the command palette show the keys in use.

A key belongs to one action only. When two actions end up with the same key, dtective stops at start and names the
file, the `[keys]` line and both actions. Give one of them other keys, or `[]`:

```toml
[keys]
find = "f"   # f was the key of Fix
fix = []     # so Fix runs from the command palette only
```

An unknown action or a key written in none of the forms above stops dtective the same way.

Some keys cannot be rebound. Move, Open and Close are the arrows, Enter, Esc, Home, End, PageUp and PageDown, which
each block reads for itself. A few plain keys belong to one place and win there: `?` in the Kconfig block shows the
full entries, and `e` and `p` in the Problems panel edit the problem and close the panel. Esc in Nodes still quits, and
the keys of the filter, the find and the palette stay the same. Quit's Ctrl keys work over popups and typed text too,
so keep one of them when you rebind Quit.

## `[zephyr]`

These entries override paths that dtective otherwise finds from the build directory.

| Entry | Type | Default | Meaning |
|-------|------|---------|---------|
| `base` | path | from the build | The Zephyr tree. With a build, its driver sources feed the Context block and its Kconfig files the Kconfig block. With a single file, its `dts/bindings` gives the bindings. |
| `workspace` | path | found | The west workspace, the directory holding `.west/`. Origin comments name files relative to it, so dtective needs it to open a file with `e` and to match problems to the rows of the Files block. |

Without a build, dtective looks for the workspace above the opened file, and for `base` in its `zephyr` directory.
