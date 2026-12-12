#!/bin/sh
# Installs the binary of the latest dtective release for this machine into ~/.local/bin, or into
# DTECTIVE_INSTALL_DIR, once it matches the release's SHA256SUMS. Runs on Linux, macOS and Git Bash:
#   curl -fsSL https://github.com/arifbalik/dtective/releases/latest/download/install.sh | sh
set -eu
base=https://github.com/arifbalik/dtective/releases/latest/download
dir=${DTECTIVE_INSTALL_DIR:-$HOME/.local/bin}
dir=${dir%/}
fail() {
    echo "dtective: $1; install it with Rust instead: cargo install dtective" >&2
    exit 1
}
exe=
case $(uname -s) in
Linux) os=linux ;;
Darwin) os=macos ;;
MINGW* | MSYS* | CYGWIN*) os=windows exe=.exe ;;
*) fail "no release binary for $(uname -s)" ;;
esac
case $(uname -m) in
x86_64 | amd64) arch=x86_64 ;;
aarch64 | arm64) arch=aarch64 ;;
*) fail "no release binary for $(uname -m)" ;;
esac
# Windows on Arm runs the x86_64 binary.
[ "$os" = windows ] && arch=x86_64
asset=dtective-$arch-$os$exe

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
curl -fsSL --fail-early -O "$base/$asset" -O "$base/SHA256SUMS" || fail "could not download $asset"
grep " $asset\$" SHA256SUMS >sum || fail "$asset is not in SHA256SUMS"
command -v sha256sum >/dev/null || command -v shasum >/dev/null ||
    fail "found neither sha256sum nor shasum to check $asset"
if command -v sha256sum >/dev/null; then sha256sum -c sum; else shasum -a 256 -c sum; fi >/dev/null ||
    fail "$asset does not match SHA256SUMS"
mkdir -p "$dir"
chmod +x "$asset"
# Windows cannot replace a running dtective.exe, such as an editor's language server, but it can rename it.
old=$dir/dtective.exe.old
rm -f "$old" 2>/dev/null || :
[ -z "$exe" ] || [ ! -e "$dir/dtective.exe" ] || mv -f "$dir/dtective.exe" "$old"
mv "$asset" "$dir/dtective$exe"
rm -f "$old" 2>/dev/null || :
# logo start: docs/media/logo.py writes this block, the dot in brackets
logo='⢹⣿⡧⠤⠤⠤⢄⠀⠀⣄⣀⠄⠀⠀⠠⣀⣠⠀⠀⡠⠤⠤⠤⢼⣿⡏
⠉⠉⠁⠀⠀⠀⠀⡵⠋⠀⠁⠀⠀⠀⠀⠈⠀⠙⢮⠀⠀⠀⠀⠈⠉⠉
⠀⠀⠀⠀⠀⠀⠍⠄⠀⢀⠔⠒⠀⠀⠒⠢⡀⠀⠠⠩⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠁⠄⠀⢽⠀⠀[⢀⡀]⠀⠀⡯⠀⠠⠈⠀⠀⠀⠀⠀⠀
⣹⣿⡇⠀⠀⠰⡁⠀⠰⡁⠀[⠰⣿⣿⠆]⠀⢈⠆⠀⢈⠆⠀⠀⢸⣿⣏
⠀⠀⠀⠀⠀⠀⡀⠂⠀⣺⠀⠀[⠈⠁]⠀⠀⣗⠀⠐⢀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⣂⠂⠀⠈⠢⠤⠀⠀⠤⠔⠁⠀⠐⣐⠀⠀⠀⠀⠀⠀
⣀⣀⡀⠀⠀⠀⠀⡳⣄⠀⡀⠀⠀⠀⠀⢀⠀⣠⢞⠀⠀⠀⠀⢀⣀⣀
⣸⣿⡗⠒⠒⠒⠊⠀⠀⠋⠉⠂⠀⠀⠐⠉⠙⠀⠀⠑⠒⠒⠒⢺⣿⣇'
# logo end
o= r=
[ ! -t 1 ] || [ -n "${NO_COLOR:-}" ] || o=$(printf '\033[38;5;208m') r=$(printf '\033[m')
printf '%s\n\n' "$logo" | sed "s/\[/$o/g; s/]/$r/g"
echo "dtective is installed in $dir"
case ":$PATH:" in
*":$dir:"*) ;;
*) echo "add $dir to your PATH to run it as dtective" ;;
esac
found=$(command -v dtective || :)
[ -z "$found" ] || [ "$found" -ef "$dir/dtective$exe" ] || echo "dtective on your PATH is $found, not this one"
