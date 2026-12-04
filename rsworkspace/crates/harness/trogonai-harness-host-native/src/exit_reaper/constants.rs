pub(super) const SCRIPT: &str = r#"trap '' INT HUP
g=
while read -r m; do
  case $m in
    +*) g="$g ${m#+}" ;;
    -*) k=; for x in $g; do [ "$x" = "${m#-}" ] || k="$k $x"; done; g=$k ;;
  esac
done
[ -n "$g" ] || exit 0
for x in $g; do kill -s TERM -- "-$x"; done
sleep 2
for x in $g; do kill -s KILL -- "-$x"; done"#;
