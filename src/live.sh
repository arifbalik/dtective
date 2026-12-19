# The live walk that dtective sends to "sh -s" over ssh. walk() in live.rs prints the same bytes on the
# board and parse() there reads both. POSIX sh and busybox only: find, readlink, sort, cat, gzip or zcat.
# $1 is the root the system is mounted at, empty on a real target.
R=$1
echo @devices
find "$R/sys/devices" -name of_node -type l 2>/dev/null | while IFS= read -r f; do
	d=${f%/of_node}
	p=$(readlink "$f")
	p=${p#*/firmware/devicetree/base}
	# A device under one of the same node, such as a UART's serial core port, is that one's.
	q=$(readlink "${d%/*}/of_node" 2>/dev/null) && [ "${q#*/firmware/devicetree/base}" = "$p" ] && continue
	# Neither is a class device, such as an MDIO bus or a regulator, nor a cpu: no driver binds them.
	if s=$(readlink "$d/subsystem"); then
		[ -d "$d/subsystem/drivers" ] && [ "${s%/bus/cpu}" = "$s" ] || continue
	fi
	v=
	if [ -L "$d/driver" ]; then
		v=$(readlink "$d/driver")
		v=${v##*/}
	fi
	printf '%s\t%s\t%s\n' "${p:-/}" "${d##*/}" "$v"
done | LC_ALL=C sort
if t=$(cat "$R/sys/kernel/debug/devices_deferred" 2>/dev/null); then
	echo @deferred
	printf '%s\n' "$t"
else
	echo '@deferred unreadable'
fi
# Each pin controller's pins, then the GPIO lines with their consumers.
find "$R/sys/kernel/debug/pinctrl" -name pinmux-pins 2>/dev/null | LC_ALL=C sort | while IFS= read -r f; do
	d=${f%/*}
	echo "@pinmux ${d##*/}"
	t=$(cat "$f" 2>/dev/null)
	printf '%s\n' "$t"
done
if t=$(cat "$R/sys/kernel/debug/gpio" 2>/dev/null); then
	echo @gpio
	printf '%s\n' "$t"
fi
if t=$(gzip -dc 2>/dev/null <"$R/proc/config.gz" || zcat 2>/dev/null <"$R/proc/config.gz"); then
	echo @config
	printf '%s\n' "$t"
else
	echo '@config absent'
fi
# The running kernel's module files, whole, and the names of the loaded modules alone: the other
# fields, such as the use count, change from one read to the next.
v=$(cat "$R/proc/sys/kernel/osrelease" 2>/dev/null)
d=$R/lib/modules/$v
if [ -r "$d/modules.alias" ]; then
	echo "@modules $v"
	cat "$d/modules.alias"
	echo
	echo @builtin
	cat "$d/modules.builtin.modinfo" 2>/dev/null
	echo
	echo @loaded
	cat "$R/proc/modules" 2>/dev/null | while read -r n _; do printf '%s\n' "$n"; done
else
	echo "@modules $v unreadable"
fi
f=$R/sys/firmware/fdt
if [ -r "$f" ]; then
	echo @fdt
	exec cat "$f"
elif [ -e "$f" ]; then
	echo '@fdt denied'
else
	echo '@fdt absent'
fi
