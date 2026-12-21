/// Room for `=`, the longest process id, and a newline.
pub(super) const ANNOUNCEMENT_BYTES: usize = 16;

/// Reads one message a line: `=` a server about to run, not confirmed yet;
/// `+` that server runs; `!` it could not be run; `-` a server was reaped.
pub(super) const SCRIPT: &str = r#"trap '' INT HUP
g=
p=
while read -r m; do
  case $m in
    =*) p=${m#=} ;;
    +*) g="$g ${m#+}"; p= ;;
    !) p= ;;
    -*) k=; for x in $g; do [ "$x" = "${m#-}" ] || k="$k $x"; done; g=$k ;;
  esac
done
[ -z "$p" ] || g="$g $p"
[ -n "$g" ] || exit 0
for x in $g; do kill -s TERM -- "-$x"; done
sleep 2
for x in $g; do kill -s KILL -- "-$x"; done"#;
