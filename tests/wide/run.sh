#!/usr/bin/env bash
# The wide test: build Zephyr applications on many boards, run the command line over every build and
# compare a summary of what it could not classify or decode with expected-summary.txt.
#
#   run.sh [build [hello|shell|drivers]...|scan|summary|all]   (default: all)
#
# See README.md for the environment.
set -euo pipefail

NAME=dtective                  # the program, and in upper case the prefix of the variables below
PREFIX=${NAME^^}
setting() { local v="${PREFIX}_$1"; printf '%s' "${!v:-$2}"; }

HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$(setting BIN "$HERE/../../target/release/$NAME")
OUT=$(setting WIDE_OUT "$PWD/wide-out")
JOBS=$(setting WIDE_JOBS 16)
BOARDS=$(setting WIDE_BOARDS "$HERE/boards.txt")
EXPECTED=$(setting WIDE_EXPECTED "$HERE/expected-summary.txt")
: "${ZEPHYR_BASE:?set ZEPHYR_BASE to the Zephyr tree to build with}"

# Driver classes switched on in the shell_module builds.
CLASSES="GPIO I2C SPI ADC DAC PWM COUNTER DMA WATCHDOG ENTROPY_GENERATOR CAN FLASH DISPLAY I2S SENSOR
DISK_ACCESS RTC LED INPUT REGULATOR GPIO_SHELL I2C_SHELL"

twister() {
	local set=$1
	shift
	nice -n 19 python3 "$ZEPHYR_BASE/scripts/twister" --build-only -j "$JOBS" --clobber-output \
		--outdir "$OUT/builds/$set" "$@" >"$OUT/logs/twister-$set.log" 2>&1 || true
}

# Builds the sets named, by default all three, each into builds/<set>.
build() {
	mkdir -p "$OUT/logs"
	(cd "$ZEPHYR_BASE" && echo "zephyr $(git rev-parse HEAD) (ZEPHYR_BASE)" && west list -f '{name} {sha} {path}') \
		>"$OUT/revisions.txt"
	local boards=() configs=()
	while read -r b; do boards+=(-p "$b"); done < <(grep -v '^#' "$BOARDS" | grep .)
	for c in $CLASSES; do configs+=(-x "CONFIG_$c=y"); done
	[ $# -gt 0 ] || set -- hello shell drivers
	for set in "$@"; do
		case $set in
		hello) twister hello "${boards[@]}" -T "$ZEPHYR_BASE/samples/hello_world" ;;
		shell) twister shell "${boards[@]}" -T "$ZEPHYR_BASE/samples/subsys/shell/shell_module" \
			-s sample.shell.shell_module "${configs[@]}" ;;
		drivers) twister drivers --integration -T "$ZEPHYR_BASE/tests/drivers/build_all" \
			-T "$ZEPHYR_BASE/samples/sysbuild/with_mcuboot" ;;
		esac
	done
}

# One build image: every command with --json, its exit status, seconds and stderr. A build that
# stopped before its devicetree gets `explain` on its log instead.
scan_one() {
	local dir=$1 id
	id=${dir#"$OUT/builds/"}
	local res="$OUT/results/${id//\//:}"
	compgen -G "$dir/*/zephyr/zephyr.dts" >/dev/null && return # a sysbuild top: its images count
	# Twister's filter stage leaves a devicetree without CMakeCache.txt in scenarios it drops.
	[ -f "$dir/zephyr/zephyr.dts" ] && [ ! -f "$dir/CMakeCache.txt" ] && return
	mkdir -p "$res"
	: >"$res/runs"
	if [ ! -f "$dir/zephyr/zephyr.dts" ]; then
		local start status=0
		start=$(date +%s%N)
		"$BIN" explain --build "$dir" "$dir/build.log" >"$res/explain.txt" 2>"$res/explain.err" || status=$?
		echo "explain $status $((($(date +%s%N) - start) / 1000000))" >>"$res/runs"
		tail -1 "$res/explain.txt" | sed -E 's/ in .*//; s/^/build without a devicetree\t/' >"$res/facts"
		return
	fi
	for cmd in board pins problems "node --all"; do
		local file=${cmd%% *} start status=0
		start=$(date +%s%N)
		# shellcheck disable=SC2086
		"$BIN" $cmd --build "$dir" --json >"$res/$file.json" 2>"$res/$file.err" || status=$?
		echo "$file $status $((($(date +%s%N) - start) / 1000000))" >>"$res/runs"
	done
	jq -r --slurpfile pins "$res/pins.json" --slurpfile problems "$res/problems.json" \
		-f "$HERE/facts.jq" "$res/node.json" >"$res/facts" 2>"$res/facts.err"
}

scan() {
	local tmp
	tmp=$(mktemp -d)
	export XDG_CONFIG_HOME=$tmp EDITOR=true VISUAL=true BIN OUT HERE
	export -f scan_one
	rm -rf "$OUT/results"
	{
		find "$OUT/builds" -path '*/zephyr/zephyr.dts' -printf '%h\n' | sed 's|/zephyr$||'
		find "$OUT/builds" -name build.log -printf '%h\n'
	} | sort -u |
		nice -n 19 xargs -P "$JOBS" -I{} bash -c 'scan_one "$1"' _ {}
	rm -rf "$tmp"
}

# Counts that stay the same from run to run on the same revisions, then the slowest commands.
summary() {
	local - r=$OUT/results
	set +e +o pipefail
	shopt -s nullglob
	{
		echo "builds by set and twister status"
		for t in "$OUT"/builds/*/twister.json; do
			jq -r --arg set "$(basename "$(dirname "$t")")" '.testsuites[] | "\($set) \(.status)"' "$t"
		done | sort | uniq -c
		echo
		echo "command runs over $(find "$r" -mindepth 1 -maxdepth 1 | wc -l) build images"
		cat "$r"/*/runs | awk '{ print $1, ($2 == 0 || ($1 == "problems" && $2 == 1)) ? "ok" : "failed" }' |
			sort | uniq -c
		grep -l panicked "$r"/*/*.err | sed 's|.*/||' | sort | uniq -c | sed 's/$/ with a panic/'
		awk -F'\t' '$1 == "nodes" { n += $2 } END { print n, "nodes" }' "$r"/*/facts
		echo
		echo "facts, as count and key, by category"
		cat "$r"/*/facts | grep -v '^nodes' | sort | uniq -c |
			awk -F'\t' '{ match($1, /^ *[0-9]+ /); print substr($1, RLENGTH + 1) "\t" $1 + 0 "\t" $2 }' |
			sort -t$'\t' -k1,1 -k2,2nr -k3,3 |
			awk -F'\t' '$1 != last { printf "\n%s\n", $1; last = $1 } { printf "%7d  %s\n", $2, $3 }'
	} >"$OUT/summary.txt"
	for d in "$r"/*/; do awk -v id="$(basename "$d")" '{ print $3, $1, id }' "$d/runs"; done |
		sort -rn | head -40 >"$OUT/slowest.txt"
	diff -u "$EXPECTED" "$OUT/summary.txt" && echo "summary matches $EXPECTED"
}

case ${1:-all} in
build) build "${@:2}" ;;
scan) scan ;;
summary) summary ;;
all) build && scan && summary ;;
*) sed -n '2,8p' "$0" && exit 2 ;;
esac
