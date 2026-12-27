pub(super) const EXIT_EXISTS: i32 = 17;
pub(super) const EXIT_NOT_A_DIRECTORY: i32 = 20;
pub(super) const EXIT_IS_A_DIRECTORY: i32 = 21;
pub(super) const EXIT_NOT_A_FILE: i32 = 22;

/// Prints the mode, size, change time and name of the entries given as arguments: how many there are, a line of numbers
/// for each, then each name and link target, ended by a NUL. An entry that vanished is left out.
///
/// Names can hold a newline, so they come after all the lines. One `stat` serves many entries.
pub(super) const ENTRIES: &str = r#"entries() {
  numbers=$(stat -c '%f %s %Y' -- "$@" 2>/dev/null)
  if [ -z "$numbers" ] || [ "$(printf '%s\n' "$numbers" | wc -l)" -ne "$#" ]; then
    [ "$#" -gt 1 ] || return 0
    for entry; do entries "$entry"; done
    return 0
  fi
  printf '%s\n%s\n' "$#" "$numbers"
  for entry; do
    printf '%s\000' "$entry"
    [ ! -L "$entry" ] || readlink -n -- "$entry"
    printf '\000'
  done
}
entries "$@"
"#;

/// `$1` the folder, `$2` 1 to go into its folders, `$3` how many entries at most, `$4` [`ENTRIES`].
///
/// `head` counts lines, so NUL and newline trade places around it.
pub(super) const LIST: &str = r#"
stat -L -- "$1" >/dev/null || exit 1
[ -d "$1" ] || exit 20
cd -- "$1" || exit 1
depth='-maxdepth 1'
[ "$2" = 0 ] || depth=
find . -mindepth 1 $depth -print0 2>/dev/null | sort -z | tr '\000\n' '\n\000' | head -n "$3" | tr '\n\000' '\000\n' |
  xargs -0 -r sh -c "$4" sh
"#;

/// `$1` the file, `$2` where to start, `$3` how many bytes or nothing for the rest, `$4` how many at most.
///
/// Prints the size of the file and how many bytes the range asks for, each on a line, then the bytes. The descriptor is
/// opened once, so the numbers and the bytes are of the same file.
pub(super) const READ: &str = r#"
stat -L -- "$1" >/dev/null || exit 1
[ ! -d "$1" ] || exit 21
[ -f "$1" ] || exit 22
exec 3<"$1" || exit 1
size=$(stat -L -c %s /proc/self/fd/3) || exit 1
want=$((size > $2 ? size - $2 : 0))
[ -z "$3" ] || [ "$want" -le "$3" ] || want=$3
printf '%s\n%s\n' "$size" "$want"
[ "$want" -le "$4" ] || want=$4
[ "$want" -eq 0 ] || dd iflag=skip_bytes,count_bytes,fullblock skip="$2" count="$want" bs=65536 status=none <&3
"#;

/// As [`READ`] with no most, but prints the range's SHA-256 in place of its bytes.
pub(super) const CHECKSUM: &str = r#"
stat -L -- "$1" >/dev/null || exit 1
[ ! -d "$1" ] || exit 21
[ -f "$1" ] || exit 22
exec 3<"$1" || exit 1
size=$(stat -L -c %s /proc/self/fd/3) || exit 1
want=$((size > $2 ? size - $2 : 0))
[ -z "$3" ] || [ "$want" -le "$3" ] || want=$3
printf '%s\n%s\n' "$size" "$want"
set -o pipefail
if [ "$want" -eq 0 ]; then sha256sum </dev/null
else dd iflag=skip_bytes,count_bytes,fullblock skip="$2" count="$want" bs=65536 status=none <&3 | sha256sum; fi
"#;

/// `$1` the file, `$2` the most bytes. Prints one byte more when there are more. Unlike [`READ`] it also takes what has
/// no size, such as a file in `/proc`.
pub(super) const READ_WHOLE: &str = r#"
stat -L -- "$1" >/dev/null || exit 1
[ ! -d "$1" ] || exit 21
head -c "$2" <"$1"
"#;

/// `$1` the file, `$2` where to write, `$3` 1 to empty it first, `$4` its new mode or nothing, `$5` its folder when that
/// is to be made. Writes stdin and prints the file's size.
///
/// A new file with a mode of its own is closed to others until it has it.
pub(super) const WRITE: &str = r#"
[ -z "$5" ] || mkdir -p -- "$5" || exit 1
[ ! -d "$1" ] || exit 21
[ -z "$4" ] || [ -e "$1" ] || (umask 077; : >"$1") || exit 1
[ "$3" = 0 ] || (: >"$1") || exit 1
dd of="$1" oflag=seek_bytes seek="$2" conv=notrunc bs=65536 status=none || exit 1
[ -z "$4" ] || chmod "$4" -- "$1" || exit 1
stat -L -c %s -- "$1"
"#;

/// Replaces the file `$1` by stdin in one step, keeping its owner and mode. A link stays and its target is replaced.
///
/// `x` guards a newline at the end of the path, which `$(...)` would drop.
pub(super) const REPLACE: &str = r#"
file=$(readlink -f -- "$1" && printf x) || exit 1
file=${file%?x}
[ -w "$file" ] || { echo 'Permission denied' >&2; exit 1; }
new=$(mktemp "${file%/*}/.edit.XXXXXX") || exit 1
if cat >"$new" && chown "$(stat -c %u:%g -- "$file")" "$new" && chmod "$(stat -c %a -- "$file")" "$new" &&
  mv -f -- "$new" "$file"; then exit 0; fi
rm -f -- "$new"
exit 1
"#;

/// `$1` the path, `$2` 1 to remove a folder with all it holds. Prints whether there was one.
pub(super) const REMOVE: &str = r#"
if [ ! -e "$1" ] && [ ! -L "$1" ]; then
  stat -- "$1" >/dev/null 2>&1 || { stat -- "$1" 2>&1 >/dev/null | grep -q 'Permission denied' && { echo 'Permission denied' >&2; exit 1; }; }
  echo 0
  exit 0
fi
if [ -d "$1" ] && [ ! -L "$1" ]; then
  if [ "$2" = 1 ]; then rm -r -f -- "$1"; else rmdir -- "$1"; fi
else
  rm -f -- "$1"
fi || exit 1
echo 1
"#;

/// `$1` the folder, `$2` 1 to make the folders above it. Prints whether it was there.
pub(super) const MKDIR: &str = r#"
if [ -d "$1" ]; then echo 1; exit 0; fi
if [ -e "$1" ] || [ -L "$1" ]; then exit 17; fi
if [ "$2" = 1 ]; then mkdir -p -- "$1"; else mkdir -- "$1"; fi || exit 1
echo 0
"#;

/// `$1` the old path, `$2` the new one, `$3` 1 to replace a file there. A folder is never replaced.
pub(super) const RENAME: &str = r#"
stat -- "$1" >/dev/null || exit 1
if [ -d "$2" ] && [ ! -L "$2" ]; then exit 17; fi
if [ "$3" = 0 ] && { [ -e "$2" ] || [ -L "$2" ]; }; then exit 17; fi
mv -f -T -- "$1" "$2"
"#;
