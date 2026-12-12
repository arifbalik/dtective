# What the reports of one build image leave unclassified or undecoded, and the problems they find,
# one "<category>\t<key>" line each. Input: the JSON of `node --all`; $pins and $problems hold
# the JSON of `pins` and `problems`.

def first_compatible: .compatible[0] // "(none)";

. as $nodes
# The pinctrl controller of the build, named by its compatible.
| ([.[] | select(.kind.word == "pinctrl" and (.compatible | length) > 0)] | min_by(.path | length)
	| .compatible[0] // "(no pinctrl node)") as $pinctrl
| ([$pins[0][] | .users[] | select(.state != null) | .node] | unique) as $decoded
# Labels, names and paths of nodes, left out of problem messages so that rows of one kind count together.
| ([.[] | .labels[], (.path | split("/") | last | split("@"))[0] // empty] | map({(.): true}) | add) as $names
| "nodes\t\(length)",
  ( $problems[0].rows[]
	| "problem \(.group) \(.severity)\t" + (.message | [splits(" ")] | map(
		. as $w | (gsub("('s)?[:,)]*$"; "")) as $c
		| if ($w | startswith("(")) then $w
		elif ($c | startswith("/")) or $names[($c | split("@"))[0] // ""] then $w | split($c) | join("…")
		else $w end) | join(" ")
		| gsub("\"[^\"]*\""; "\"…\"") | gsub("\\b(0x[0-9a-f]+|[0-9]+)\\b"; "N")) ),
  ( $nodes[]
	| ( select(.path != "/" and .binding.file != null and (.compatible | length) > 0 and .kind == null)
		| "no kind despite a binding\t\(first_compatible)" ),
	  ( select(.path != "/" and (.compatible | length) > 0 and .binding.none != null
			and (.binding.none | test("needs none") | not))
		| "no binding\t\(first_compatible)" ),
	  ( select(.kind.family == "other") | "unknown binding folder\t\(.kind.word)" ),
	  ( select(.kind.word == "serial" and .status == "okay" and .kind.fact == null)
		| "serial without speed\t\(first_compatible)" ),
	  ( select((.kind.word == "memory" or .kind.word == "partition") and .kind.region == null)
		| "\(.kind.word) without region\t\(first_compatible)" ),
	  ( select(.status == "okay" and (.compatible | length) > 0 and .binding.file != null
			and (.kconfig.drivers | length) == 0 and .kconfig.note == null)
		| "no driver and no reason\t\(first_compatible)" ),
	  ( select(.status == "okay" and ([.files.layers[].added[].name] | index("pinctrl-0"))
			and ([.path] | inside($decoded) | not))
		| "pinctrl not decoded\t\($pinctrl)" ),
	  ( .files.layers[1:][] | select([.added, .changed, .deleted, .problems] | add | length == 0)
		| "file row without a change\t\(.place | sub(":[0-9]+$"; ""))" ) )
