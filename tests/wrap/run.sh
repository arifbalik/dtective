#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Builds tests/wrap/app once per devicetree mistake with the dtective Zephyr module, so each failed compile or link
# shows the compiler's error and dtective's explanation under it. Run it from a west workspace with the Zephyr SDK:
#
#   tests/wrap/run.sh [BOARD] [CASE...]
#
# BOARD defaults to stm32u083c_dk, the board the cases are written for. Builds go to $TMPDIR/dtective-wrap/<case>
# and each log to <case>.log there. The dtective on PATH is the one the module runs: put target/release first to try
# this checkout (cargo build --release && PATH=$PWD/target/release:$PATH tests/wrap/run.sh).
set -u
here=$(cd "$(dirname "$0")" && pwd)
board=${1:-stm32u083c_dk}
[ $# -gt 0 ] && shift
cases=${*:-ok disabled overlay_disabled alias_disabled no_driver kconfig_off no_binding bad_label label_case label_macro
  bad_path path_at no_child no_alias no_chosen no_prop prop_dashes no_gpios idx_range no_reg no_irq no_pinctrl_state
  deleted_node inst_no_compat inst_disabled inst_range get_one_none no_devicetree_h no_device_h cpp_disabled cpp_no_devicetree_h not_devicetree
  configure_bad_label}
out=${TMPDIR:-/tmp}/dtective-wrap
mkdir -p "$out"
for c in $cases; do
  extra=""
  [ -f "$here/app/cases/$c.overlay" ] && extra="$extra -DEXTRA_DTC_OVERLAY_FILE=$here/app/cases/$c.overlay"
  [ -f "$here/app/cases/$c.conf" ] && extra="$extra -DEXTRA_CONF_FILE=$here/app/cases/$c.conf"
  printf '\n\033[1m=== %s\033[0m\n' "$c"
  # shellcheck disable=SC2086
  west build -p -b "$board" -d "$out/$c" "$here/app" -- -DCASE="$c" -DZEPHYR_EXTRA_MODULES="$here/../.." $extra \
    >"$out/$c.log" 2>&1
  echo "west build exited $?"
  # The compiler's error and what follows it, else the tail of the log.
  grep -n -m1 -E 'error:|undefined reference|devicetree error' "$out/$c.log" >/dev/null &&
    sed -n "$(grep -n -m1 -E '^(FAILED:|devicetree error)' "$out/$c.log" | cut -d: -f1),\$p" "$out/$c.log" |
      grep -v -E ' wrap --build |^\s+from |^In file included|^ninja: build stopped|^FATAL ERROR: command exited|^\[' ||
    tail -3 "$out/$c.log"
done
