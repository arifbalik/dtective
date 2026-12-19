#!/usr/bin/env bash
# The Linux wide test: run the command line over every dtb of kernel build directories and write a
# summary of how each tree was read and what failed.
#
#   linux.sh [scan|all] BUILD_DIR...   (default: all)
#   linux.sh summary
#
# See README.md for the environment.
set -euo pipefail

NAME=dtective                  # the program, and in upper case the prefix of the variables below
PREFIX=${NAME^^}
setting() { local v="${PREFIX}_$1"; printf '%s' "${!v:-$2}"; }

HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$(setting BIN "$HERE/../../target/release/$NAME")
OUT=$(setting WIDE_OUT "$PWD/wide-linux")
JOBS=$(setting WIDE_JOBS 16)

# Paths, numbers and quoted names left out of a message, so that messages of one kind count together.
generic() { sed -E 's|/[^ :,;]*|…|g; s/"[^"]*"/"…"/g; s/`[^`]*`/`…`/g; s/\b(0x[0-9a-f]+|[0-9]+)\b/N/g'; }

# One dtb: each command with --json, their exit status, milliseconds and stderr, then the fact
# lines of facts.
scan_one() {
	local build=$1 dtb=$2 rel res
	rel=${dtb#"$build/arch/"}
	res="$OUT/results/$(basename "$build")/${rel//\//:}"
	mkdir -p "$res"
	: >"$res/runs"
	for cmd in "node --all" problems pins; do
		local file=${cmd%% *} start status=0
		start=$(date +%s%N)
		# shellcheck disable=SC2086
		"$BIN" $cmd --build "$dtb" --json </dev/null >"$res/$file.json" 2>"$res/$file.err" || status=$?
		echo "$file $status $((($(date +%s%N) - start) / 1000000))" >>"$res/runs"
	done
	{
		while read -r file status _; do
			grep -q panicked "$res/$file.err" && printf 'panic\t%s: %s\n' "$file" \
				"$(grep -m1 panicked "$res/$file.err" | generic)"
			# problems exits 1 when it finds problems.
			[ "$status" = 0 ] || { [ "$file" = problems ] && [ "$status" = 1 ]; } ||
				printf 'non-zero exit\t%s %s: %s\n' "$file" "$status" "$(head -1 "$res/$file.err" | generic)"
		done <"$res/runs"
		jq -r '"read\t" + if .no_origins == null then "with origins"
			else "from the blob: " + .no_origins end' "$res/problems.json" 2>/dev/null | generic
		jq -r '.rows[] | select(.group == "syntax") | "syntax error\t" + .message' "$res/problems.json" \
			2>/dev/null | generic
		jq -r '.rows[] | "problem\t\(.group) \(.severity)"' "$res/problems.json" 2>/dev/null
		jq -r 'if length == 0 then "pins\tnone used" else empty end' "$res/pins.json" 2>/dev/null
		# Nodes and properties against the blob as dtc reads it back: a parse error in the annotated
		# text leaves some out, and the command line shows no parse errors. The properties are those
		# in effect in the node's file rows, so the ones dtc makes and no source has are left out on
		# both sides: phandle and the contents of __symbols__ and the fixup nodes. A tree read from the
		# blob has no file rows, so only its nodes count.
		local blob
		blob=$("$build/scripts/dtc/dtc" -q -I dtb -O dts "$dtb" 2>/dev/null) || return 0
		jq -r --argjson nodes "$(grep -c '{$' <<<"$blob")" --argjson props "$(awk '
			/^\t__[a-z_]+__ \{$/ { skip = 1 } skip && /^\t\};$/ { skip = 0; next }
			!skip && /^\t.*;$/ && !/^\t*\};$/ && !/^\t*phandle = / { n++ } END { print n + 0 }' <<<"$blob")" '
			length as $n
			| (.[0].no_origins != null) as $blob
			| ([.[] | select(.path | startswith("/__") | not)
				| [.files.layers[] | .added[], .changed[] | select(.in_effect) | .name] | unique - ["phandle"]
				| length] | add) as $p
			| if $n != $nodes then "tree unlike the blob\t\($n - $nodes) nodes" else empty end,
			  if $blob then empty elif $p < $props then "tree unlike the blob\tfewer properties"
			  elif $p > $props then "tree unlike the blob\tmore properties" else empty end' \
			"$res/node.json" 2>/dev/null
	} >"$res/facts"
}

scan() {
	local tmp
	tmp=$(mktemp -d)
	export XDG_CONFIG_HOME=$tmp EDITOR=true VISUAL=true BIN OUT
	export -f scan_one generic
	rm -rf "$OUT/results"
	for build in "$@"; do
		build=$(cd "$build" && pwd)
		local start res=$OUT/results/$(basename "$build")
		start=$(date +%s%N)
		mkdir -p "$res"
		echo "Linux $(cat "$build/include/config/kernel.release"), $("$build/scripts/dtc/dtc" --version)" >"$res/version"
		find "$build"/arch/*/boot/dts -name '*.dtb' | sort |
			nice -n 19 xargs -P "$JOBS" -I{} bash -c 'scan_one "$1" "$2"' _ "$build" {}
		echo $((($(date +%s%N) - start) / 1000000)) >"$res/wall"
	done
	rm -rf "$tmp"
}

# Per build directory: the dtbs, how they were read, what failed, the slowest dtbs and the times.
summary() {
	local - r=$OUT/results
	set +e +o pipefail
	shopt -s nullglob
	for b in "$r"/*/; do
		local name
		name=$(basename "$b")
		echo "$name: $(find "$b" -mindepth 1 -maxdepth 1 -type d | wc -l) dtbs, $(cat "$b/version")"
		echo
		echo "command runs"
		cat "$b"/*/runs | awk '{ print $1, ($2 == 0 || ($1 == "problems" && $2 == 1)) ? "ok" : "failed" }' |
			sort | uniq -c
		echo "$(grep -l panicked "$b"/*/*.err | wc -l) with a panic"
		echo
		echo "facts, as count and key, by category"
		cat "$b"/*/facts | sort | uniq -c |
			awk -F'\t' '{ match($1, /^ *[0-9]+ /); print substr($1, RLENGTH + 1) "\t" $1 + 0 "\t" $2 }' |
			sort -t$'\t' -k1,1 -k2,2nr -k3,3 |
			awk -F'\t' '$1 != last { printf "\n%s\n", $1; last = $1 } { printf "%7d  %s\n", $2, $3 }'
		echo
		echo "slowest dtbs, milliseconds for the three commands"
		for d in "$b"/*/; do awk -v id="$(basename "$d")" '{ t += $3 } END { print t, id }' "$d/runs"; done |
			sort -rn | head -10 | awk '{ printf "%7d  %s\n", $1, $2 }'
		echo
		cat "$b"/*/runs | awk -v wall="$(cat "$b/wall" 2>/dev/null)" \
			'{ t += $3 } END { printf "time: %.1f s in the commands, %.1f s wall clock\n", t / 1000, wall / 1000 }'
		echo
		echo
	done >"$OUT/summary.txt"
	echo "summary in $OUT/summary.txt"
}

case ${1:-all} in
scan) scan "${@:2}" ;;
summary) summary ;;
all) scan "${@:2}" && summary ;;
*) if [ -d "$1" ]; then scan "$@" && summary; else sed -n '2,8p' "$0" && exit 2; fi ;;
esac
