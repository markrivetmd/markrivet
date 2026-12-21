#!/usr/bin/env bash
# Package a release build of markrivet, after checking it is the binary it
# claims to be. The release workflow runs this on each build; running it locally
# gives the same checks and the same archive.
#
#   bash tools/release-archive.sh TARGET VERSION COMMIT OUTDIR
#
# TARGET is x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu or
# aarch64-apple-darwin, and the binary is target/release/markrivet, built
# natively for it. The script refuses, exiting non-zero with the reason, unless:
#
#   - the binary is an executable for TARGET's system and machine;
#   - on Linux, no GLIBC_ version it needs (every entry of .gnu.version_r,
#     whatever its flags, since the loader checks them all) is above the floor,
#     2.34;
#   - on macOS, the oldest system it declares is not above the floor, 11.0, it
#     loads only libraries the system ships, and its code signature (the linker's
#     ad-hoc one, without which Apple silicon runs nothing) is intact;
#   - `markrivet --version` prints exactly "markrivet VERSION COMMIT": not
#     "-dirty", not "unknown", not another commit.
#
# It then writes OUTDIR/markrivet-TARGET.tar.gz holding markrivet-TARGET/ with
# markrivet, plus LICENSE and README.md as COMMIT holds them. Owners, modes,
# order and the mtime (the commit's) are fixed, macOS attributes are left out and
# gzip stores no name or time, so the archive's bytes depend only on the binary,
# the commit and the system's tar and gzip. The archive
# is read back and must hold exactly those four entries, the binary
# byte-identical and executable.
set -euo pipefail
export LC_ALL=C
umask 022

GLIBC_FLOOR=2.34
MACOS_FLOOR=11.0

die() { echo "release-archive: $*" >&2; exit 1; }

[ $# -eq 4 ] || die "usage: release-archive.sh TARGET VERSION COMMIT OUTDIR"
target=$1 version=$2 commit=$3 outdir=$4

case $target in
x86_64-unknown-linux-gnu) system=linux format='ELF 64-bit LSB *, x86-64, *' tools=readelf ;;
aarch64-unknown-linux-gnu) system=linux format='ELF 64-bit LSB *, ARM aarch64, *' tools=readelf ;;
aarch64-apple-darwin) system=macos format='Mach-O 64-bit executable arm64' tools='vtool otool codesign touch' ;;
*) die "unsupported target '$target' (x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu or aarch64-apple-darwin)" ;;
esac
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "VERSION '$version' is not X.Y.Z"
[[ $commit =~ ^[0-9a-f]{40}$ ]] || die "COMMIT '$commit' is not a full 40-hex commit id"
[ -n "$outdir" ] || die "OUTDIR is empty"

# shellcheck disable=SC2086 # tools is a list of words
for tool in file tar gzip git cmp $tools; do
  command -v "$tool" >/dev/null || die "needs $tool"
done

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
bin=$root/target/release/markrivet
{ [ -f "$bin" ] && [ -x "$bin" ]; } || die "no executable $bin: build it with cargo build --locked --release -p markrivet-cli --bin markrivet"

# Machine: an archive named for one target must carry that target's binary.
kind=$(file -b "$bin") || die "file failed on $bin"
# shellcheck disable=SC2254 # format is a pattern
case $kind in
$format) ;;
*) die "$bin is not an executable for $target: $kind" ;;
esac

# not_above FLOOR VERSION: whether dotted VERSION is at most FLOOR.
not_above() { [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n1)" = "$1" ]; }

# glibc floor: the highest GLIBC_ version the binary needs.
check_linux() {
  local versions glibc bad highest
  versions=$(readelf -W --version-info "$bin") || die "readelf failed on $bin"
  glibc=$(printf '%s\n' "$versions" | awk '
    /^Version needs section/ { inr = 1; next }
    /^Version (symbols|definition) section/ { inr = 0; next }
    inr { for (i = 1; i < NF; i++) if ($i == "Name:" && $(i + 1) ~ /^GLIBC_/) print $(i + 1) }
  ') || die "cannot read the version needs of $bin"
  [ -n "$glibc" ] || die "$bin lists no GLIBC_ version needs: not a dynamically linked glibc binary"
  bad=$(printf '%s\n' "$glibc" | grep -vE '^GLIBC_[0-9]+(\.[0-9]+)+$' || true)
  [ -z "$bad" ] || die "$bin needs a glibc version that is not numeric: $(printf '%s' "$bad" | paste -sd' ' -)"
  highest=$(printf '%s\n' "$glibc" | sed 's/^GLIBC_//' | sort -uV | tail -n1)
  not_above "$GLIBC_FLOOR" "$highest" ||
    die "$bin needs GLIBC_$highest, above the floor GLIBC_$GLIBC_FLOOR: build it against an older glibc (the release workflow builds in ubuntu:22.04, glibc 2.35)"
  needs="GLIBC_$highest at most"
}

# macOS floor, libraries and signature.
check_macos() {
  local build minos linked foreign
  build=$(vtool -show-build "$bin") || die "vtool failed on $bin"
  minos=$(printf '%s\n' "$build" | awk '$1 == "minos" { print $2 }')
  [[ $minos =~ ^[0-9]+(\.[0-9]+)+$ ]] || die "cannot read the oldest macOS $bin declares: '$minos'"
  not_above "$MACOS_FLOOR" "$minos" ||
    die "$bin needs macOS $minos, above the floor $MACOS_FLOOR: unset MACOSX_DEPLOYMENT_TARGET"
  # The first line names the binary itself.
  linked=$(otool -L "$bin" | awk 'NR > 1 { print $1 }') || die "otool failed on $bin"
  [ -n "$linked" ] || die "$bin lists no libraries: otool read nothing"
  foreign=$(printf '%s\n' "$linked" | grep -vE '^(/usr/lib/|/System/Library/)' || true)
  [ -z "$foreign" ] || die "$bin loads libraries macOS does not ship: $(printf '%s' "$foreign" | paste -sd' ' -)"
  codesign --verify --strict "$bin" || die "$bin has no intact code signature"
  needs="macOS $minos or later"
}
"check_$system"

# Identity: the binary names the release commit, built from a clean tree.
want="markrivet $version $commit"
got=$("$bin" --version) || die "$bin --version failed"
if [ "$got" != "$want" ]; then
  case $got in
  *-dirty) die "identity mismatch: $bin was built from a tree with changes (-dirty): '$got', expected '$want'" ;;
  *unknown) die "identity mismatch: $bin names no commit (unknown, built outside a git checkout or one git refused): '$got', expected '$want'" ;;
  *) die "identity mismatch: $bin prints '$got', expected '$want'" ;;
  esac
fi

mtime=$(git -C "$root" log -1 --format=%ct "$commit^{commit}") || die "cannot read the commit time of $commit"
[[ $mtime =~ ^[0-9]+$ ]] || die "commit time '$mtime' is not a number"

name=markrivet-$target
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
chmod 0755 "$stage/$name"
cp "$bin" "$stage/$name/markrivet"
# From COMMIT, not the working tree, so local edits cannot reach the archive.
for doc in LICENSE README.md; do
  git -C "$root" show "$commit:$doc" >"$stage/$name/$doc" || die "cannot read $doc at $commit"
done
chmod 0755 "$stage/$name/markrivet"
chmod 0644 "$stage/$name/LICENSE" "$stage/$name/README.md"

mkdir -p "$outdir"
archive=$outdir/$name.tar.gz
entries=("$name/" "$name/LICENSE" "$name/README.md" "$name/markrivet")
if [ "$system" = linux ]; then
  tar --create --file=- --directory="$stage" --format=gnu --sort=name \
    --owner=0 --group=0 --numeric-owner --mtime="@$mtime" "$name"
else
  # bsdtar takes the mtime from the files and the order from the arguments.
  # Files with attributes, such as com.apple.provenance, would gain a second
  # "._" entry each.
  TZ=UTC touch -t "$(TZ=UTC date -r "$mtime" +%Y%m%d%H%M.%S)" "${entries[@]/#/$stage/}"
  tar --create --file=- --directory="$stage" --format=ustar --no-recursion \
    --no-mac-metadata --no-xattrs --no-acls --no-fflags \
    --uid=0 --gid=0 --uname='' --gname='' "${entries[@]}"
fi | gzip -n -9 >"$stage/archive.tar.gz"
mv "$stage/archive.tar.gz" "$archive"

listing=$(tar -tzf "$archive") || die "cannot list $archive"
expected=$(printf '%s\n' "${entries[@]}")
[ "$listing" = "$expected" ] || die "$archive holds $(printf '%s' "$listing" | paste -sd' ' -), expected $(printf '%s' "$expected" | paste -sd' ' -)"
mode=$(tar -tvzf "$archive" "$name/markrivet" | awk '{ print $1 }') || die "cannot read the binary's mode in $archive"
[ "$mode" = "-rwxr-xr-x" ] || die "the binary in $archive has mode $mode, not -rwxr-xr-x"
tar -xOzf "$archive" "$name/markrivet" | cmp -s - "$bin" || die "the binary in $archive differs from $bin"

echo "release-archive: $archive ($want, needs $needs)"
