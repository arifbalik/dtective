#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Builds tests/wrap/app once per devicetree mistake with the dtective Zephyr module and shows, in colour, what the
# build prints when it fails: the compiler's or linker's error and dtective's explanation under it. Run it from a
# west workspace with the Zephyr SDK:
#
#   tests/wrap/run.sh [BOARD] [CASE...]
#
# BOARD defaults to stm32u083c_dk, the board the cases are written for. Builds go to $TMPDIR/dtective-wrap/<case>,
# each full log to <case>.log there (view one in colour with less -R). The dtective on PATH is the one the module
# runs: put target/release first to try this checkout (cargo build --release && PATH=$PWD/target/release:$PATH
# tests/wrap/run.sh). The command lines ninja prints for a failed step are left out; nothing else is.
set -u
here=$(cd "$(dirname "$0")" && pwd)
board=${1:-stm32u083c_dk}
[ $# -gt 0 ] && shift
cases=${*:-ok disabled overlay_disabled alias_disabled no_driver kconfig_off no_binding bad_label label_case label_macro
  bad_path path_at no_child no_alias no_chosen no_prop prop_dashes no_gpios idx_range no_reg no_irq no_pinctrl_state
  deleted_node inst_no_compat inst_disabled inst_range get_one_none no_devicetree_h no_device_h cpp_disabled
  cpp_no_devicetree_h not_devicetree configure_bad_label}
out=${TMPDIR:-/tmp}/dtective-wrap
mkdir -p "$out"
summary=""
for c in $cases; do
  extra=""
  [ -f "$here/app/cases/$c.overlay" ] && extra="$extra -DEXTRA_DTC_OVERLAY_FILE=$here/app/cases/$c.overlay"
  [ -f "$here/app/cases/$c.conf" ] && extra="$extra -DEXTRA_CONF_FILE=$here/app/cases/$c.conf"
  printf '\n\033[1;7m %s \033[0m\n\n' "$c"
  # Ninja keeps the compiler's colours only on a terminal or when asked.
  # shellcheck disable=SC2086
  CLICOLOR_FORCE=1 west build -p -b "$board" -d "$out/$c" "$here/app" -- -DCASE="$c" \
    -DZEPHYR_EXTRA_MODULES="$here/../.." $extra >"$out/$c.log" 2>&1
  status=$?
  plain=$(sed 's/\x1b\[[0-9;]*[mK]//g' "$out/$c.log")
  # From the failed step, or the configure error, to the end of what it printed.
  from=$(printf '%s\n' "$plain" | grep -n -m1 -E '^(FAILED: |devicetree error|CMake Error)' | cut -d: -f1)
  if [ -n "$from" ]; then
    sed -n "$from,\$p" "$out/$c.log" | sed 's/\x1b\[[0-9;]*[mK]//g' | grep -n -E '^\[[0-9]+/[0-9]+\] |^ninja: build stopped|^-- Configuring incomplete' |
      head -1 | cut -d: -f1 >"$out/.end"
    end=$(cat "$out/.end")
    sed -n "$from,\$p" "$out/$c.log" | sed -n "1,${end:-\$}p" | grep -v ' wrap --build '
  else
    tail -1 "$out/$c.log"
  fi
  explained=$(printf '%s\n' "$plain" | grep -c 'on the error above')
  summary="$summary$(printf '%-20s  build exit %s  explanations %s' "$c" "$status" "$explained")\n"
done
rm -f "$out/.end"
printf '\n\033[1mSummary\033[0m\n%b' "$summary"
