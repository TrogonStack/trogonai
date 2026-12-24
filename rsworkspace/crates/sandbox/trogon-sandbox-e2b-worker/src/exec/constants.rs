use std::time::Duration;

/// The unprivileged user E2B sandboxes run commands as unless a request names another.
pub(crate) const DEFAULT_USER: &str = "user";

/// The user that checks an unbound `Preparing` launch's execution path and processes. It must be able to read every
/// process and any user's execution directory.
pub(crate) const ABANDONED_PREPARING_USER: &str = "root";

/// Header E2B's edge reads the traffic token from on ports that are not public.
pub(crate) const TRAFFIC_TOKEN_HEADER: &str = "e2b-traffic-access-token";

/// Prefix of the per-execution directory the launcher keeps its output and exit marker in.
pub(crate) const EXECUTION_DIRECTORY_PREFIX: &str = "/tmp/.trogon-exec-";

/// The JetStream key-value bucket that holds durable command launch custody.
pub(crate) const COMMAND_CUSTODY_BUCKET: &str = "sandbox-e2b-command-custody";

/// Largest custody record the bucket accepts.
pub(crate) const MAX_CUSTODY_RECORD_BYTES: usize = 8192;

/// The only custody record layout this worker reads and writes.
pub(crate) const CUSTODY_RECORD_VERSION: u32 = 1;

/// Length of a launch fingerprint, a hex SHA-256 digest.
pub(crate) const LAUNCH_FINGERPRINT_HEX_LEN: usize = 64;

/// Longest identity, in bytes, a custody owner may carry for the lease or sandbox.
pub(crate) const MAX_LEASE_IDENTITY_BYTES: usize = 1024;
pub(crate) const MAX_SANDBOX_IDENTITY_BYTES: usize = 128;

/// How long a helper script may run through envd.
pub(crate) const SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a deadline probe or watchdog script may run through envd.
pub(crate) const DEADLINE_SCRIPT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a foreground command is checked for its native end.
pub(crate) const FOREGROUND_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long the deadline supervisor waits before retrying an uncertain reconciliation.
pub(crate) const SUPERVISOR_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// How often the worker tries to settle a launch whose reply it lost.
pub(crate) const LOST_LAUNCH_ATTEMPTS: usize = 3;

/// How long the worker waits before it tries again to settle a launch whose reply it lost.
pub(crate) const LOST_LAUNCH_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Largest exit marker, in bytes, the worker will read.
pub(crate) const MAX_EXIT_MARKER_BYTES: usize = 64;

/// Largest deadline outcome marker, in bytes, the worker will read.
pub(crate) const MAX_DEADLINE_OUTCOME_BYTES: usize = 128;

/// Exit code the identity probe reports when no process of the group is left.
pub(crate) const PROCESS_ABSENT_EXIT_CODE: i32 = 44;

/// Runs a launcher's directory removal once its output has been settled.
pub(crate) const REMOVE_DIRECTORY_SCRIPT: &str = "rm -rf -- \"$1\"";

/// Applies a requested file mode after an upload.
pub(crate) const CHMOD_SCRIPT: &str = "chmod \"$1\" -- \"$2\"";

/// Starts the runner and prints its identity. The command may only start once `launched`, a symlink that names the
/// runner, exists: a symlink is created whole and only once, so [`SETTLE_LOST_LAUNCH_SCRIPT`] can take its place.
pub(crate) const LAUNCH_SCRIPT: &str = r#"d=$1; budget=$2; expiry=$3; watchdog=$4; release=$5; shift 5
set +m
umask 077
for tool in bash setsid nohup sleep mkdir mv rm ln readlink; do command -v "$tool" >/dev/null || exit 126; done
[ -r /proc/self/stat ] || exit 126
mkdir -- "$d" || exit 1
nohup setsid bash -c 'd=$1; shift
: >"$d/runner-ready"
n=0; while [ ! -e "$d/ready" ] && [ "$n" -lt 1000 ]; do sleep 0.01; n=$((n+1)); done
[ -e "$d/ready" ] || exit 125
# Keep the collector alive until its foreground command supplies the real TERM result.
trap : TERM
"$@" >"$d/out" 2>"$d/err" </dev/null
printf "%s\n" "$?" >"$d/exit.tmp"; mv "$d/exit.tmp" "$d/exit"
while :; do
  live=0
  for path in /proc/[0-9]*/stat; do
    IFS= read -r line 2>/dev/null <"$path" || continue
    p=${line%% *}; fields=${line##*) }; set -- $fields
    if [ "$p" != "$$" ] && [ "$1" != Z ] && [ "$3" = "$$" ] && [ "$4" = "$$" ]; then live=1; break; fi
  done
  [ "$live" = 1 ] || break
  sleep 0.05
done' bash "$d" "$@" >/dev/null 2>&1 </dev/null &
p=$!
n=0; while [ ! -e "$d/runner-ready" ] && [ "$n" -lt 200 ]; do sleep 0.01; n=$((n+1)); done
[ -e "$d/runner-ready" ] || { kill "$p" 2>/dev/null; exit 1; }
if ! IFS= read -r line <"/proc/$p/stat"; then kill "$p" 2>/dev/null; exit 1; fi
fields=${line##*) }; set -- $fields
[ "$3" = "$p" ] && [ "$4" = "$p" ] || { kill "$p" 2>/dev/null; exit 1; }
shift 19; started=$1
if [ "$expiry" != 0 ]; then
  delay=$(printf '%s.%03d' "$((budget / 1000))" "$((budget % 1000))")
  nohup setsid bash -c "$watchdog" bash "$d" "$expiry" KILL "$p" "$started" "$delay" >/dev/null 2>&1 </dev/null &
  n=0; while [ ! -e "$d/watchdog-ready" ] && [ "$n" -lt 200 ]; do sleep 0.01; n=$((n+1)); done
  [ -e "$d/watchdog-ready" ] || { kill -KILL -- "-$p" 2>/dev/null; exit 1; }
fi
ln -s "$p $started" "$d/launched" || { kill -KILL -- "-$p" 2>/dev/null; exit 1; }
printf '%s %s\n' "$p" "$started"
[ "$release" = immediate ] && : >"$d/ready"
exit 0
"#;

pub(crate) const PROCESS_IDENTITY: &str = r#"p=$1
if IFS= read -r line 2>/dev/null <"/proc/$p/stat"; then
  fields=${line##*) }; set -- $fields
  if [ "$1" != Z ]; then
    [ "$3" = "$p" ] && [ "$4" = "$p" ] || exit 45
    shift 19; printf '%s %s\n' "$p" "$1"; exit 0
  fi
fi
for path in /proc/[0-9]*/stat; do
  IFS= read -r line 2>/dev/null <"$path" || continue
  fields=${line##*) }; set -- $fields
  if [ "$1" != Z ] && [ "$3" = "$p" ] && [ "$4" = "$p" ]; then exit 45; fi
done
exit 44
"#;

pub(crate) const KILL_SCRIPT: &str = r#"d=$1; s=$2; p=$3; expected=$4
IFS= read -r line <"/proc/$p/stat" || exit 1
fields=${line##*) }; set -- $fields
[ "$3" = "$p" ] && [ "$4" = "$p" ] || exit 1
shift 19
[ "$1" = "$expected" ] || exit 1
kill -s "$s" -- "-$p" 2>/dev/null || exit 1
[ "$s" = KILL ] || exit 0
n=0
while [ "$n" -lt 200 ]; do
  live=0
  for path in /proc/[0-9]*/stat; do
    IFS= read -r line 2>/dev/null <"$path" || continue
    fields=${line##*) }; set -- $fields
    if [ "$1" != Z ] && [ "$3" = "$p" ] && [ "$4" = "$p" ]; then live=1; break; fi
  done
  if [ "$live" = 0 ]; then
    if [ ! -e "$d/exit" ]; then printf '137\n' >"$d/exit.tmp" && mv -- "$d/exit.tmp" "$d/exit"; fi
    exit 0
  fi
  sleep 0.01 || exit 1
  n=$((n+1))
done
exit 1
"#;

/// Settles a launch whose reply was lost. Prints nothing once the command is stopped, or can never start, and its
/// directory is gone; prints the runner's identity when its group could not be proven gone. Safe to repeat.
///
/// A runner that may have been released is stopped only once it can never be: a link to a place that does not exist
/// takes the name the runner waits for, so [`RELEASE_SCRIPT`] can no longer write it. A released one is left running.
/// Once that runner's directory is gone nothing shows whether it was released, so the script then fails.
///
/// While the launcher may still arrive, an empty file takes the directory's place so that its `mkdir` fails.
/// The directory is renamed before it is removed, so nothing still running can write into it meanwhile.
pub(crate) const SETTLE_LOST_LAUNCH_SCRIPT: &str = r#"d=$1; launcher=$2; stop=$3; probe=$4
umask 077
rm -rf -- "$d".gone.*
if [ "$launcher" = ended ]; then
  [ -d "$d" ] || exit 0
elif [ "$launcher" = releasing ]; then
  if ! ln -s withheld/release "$d/ready" 2>/dev/null && [ ! -L "$d/ready" ]; then
    [ -e "$d/ready" ] && readlink -- "$d/launched"
    exit
  fi
elif (set -C; : >"$d") 2>/dev/null || [ -f "$d" ]; then
  exit 0
fi
ln -s lost "$d/launched" 2>/dev/null
identity=$(readlink -- "$d/launched") || exit 1
if [ "$identity" != lost ]; then
  p=${identity% *}
  bash -c "$stop" bash "$d" KILL "$p" "${identity#* }" 2>/dev/null
  found=$(bash -c "$probe" bash "$p"); code=$?
  # Another start time under the same pid also proves the group ended: a pid is not reused while its group lives.
  if [ "$code" != 44 ] && { [ "$code" != 0 ] || [ "$found" = "$identity" ]; }; then
    printf '%s\n' "$identity"; exit 0
  fi
fi
mv -- "$d" "$d.gone.$$" && rm -rf -- "$d.gone.$$"
"#;

/// Proves an unbound `Preparing` launch left nothing in the guest and fences any late bootstrap. Exits 0 when no
/// launcher or runner process still names the execution directory and its path is free or already fenced by a
/// trusted empty marker file; exits 1 while any of them remains or the guest cannot be inspected completely.
/// Creating the empty marker makes a later launcher's `mkdir` fail.
///
/// The fence relies on the supported guest model: the proof runs as root, `/tmp` is a sticky root-owned directory, and
/// a root-owned marker cannot be removed or replaced by an unprivileged guest user. A guest root identity is trusted
/// because the worker itself uses root and `run_as_user: root` is an explicit privileged guest identity.
pub(crate) const SETTLE_ABANDONED_PREPARING_SCRIPT: &str = r#"d=$1; proc=${2:-/proc}
umask 077
[ -d /tmp ] && [ ! -L /tmp ] && [ -k /tmp ] || exit 1
if [ "$EUID" = 0 ]; then
  [ "$(stat -c '%u' /tmp 2>/dev/null)" = 0 ] || exit 1
fi
[ -r "$proc/self/stat" ] || exit 1
gone() {
  local n=0 line state
  while [ -e "$1" ] && [ "$n" -lt 20 ]; do
    if IFS= read -r line 2>/dev/null <"$1/stat"; then
      case "$line" in *') '*)
        state=${line##*) }; state=${state%% *}
        case "$state" in Z|X|x) return 0 ;; esac
      ;; esac
    fi
    sleep 0.01; n=$((n+1))
  done
  [ ! -e "$1" ]
}
seen=0
for dir in "$proc"/[0-9]*; do
  case "$dir" in *'[0-9]*') exit 1 ;; esac
  seen=1
  [ -d "$dir" ] || continue
  p=${dir##*/}
  [ "$p" = "$$" ] && continue
  if ! IFS= read -r line 2>/dev/null <"$dir/stat"; then
    gone "$dir" && continue
    exit 1
  fi
  case "$line" in *') '*) ;; *)
    gone "$dir" && continue
    exit 1
  esac
  state=${line##*) }; state=${state%% *}
  case "$state" in Z|X|x) continue ;; esac
  if [ ! -f "$dir/cmdline" ] || [ -L "$dir/cmdline" ]; then
    gone "$dir" && continue
    exit 1
  fi
  args=()
  if ! mapfile -d '' -t args 2>/dev/null <"$dir/cmdline"; then
    gone "$dir" && continue
    exit 1
  fi
  for arg in "${args[@]}"; do
    if [ "$arg" = "$d" ]; then exit 1; fi
  done
done
[ "$seen" = 1 ] || exit 1
if [ -e "$d" ] || [ -L "$d" ]; then
  [ -f "$d" ] && [ ! -L "$d" ] && [ ! -s "$d" ] && [ -O "$d" ] || exit 1
  info=$(stat -c '%u %a' -- "$d" 2>/dev/null) || exit 1
  set -- $info
  if [ "$#" != 2 ] || [ "$1" != "$EUID" ] || [ "$2" != 600 ]; then
    exit 1
  fi
  exit 0
fi
(set -C; : >"$d") 2>/dev/null || exit 1
[ -f "$d" ] && [ ! -L "$d" ] && [ ! -s "$d" ] && [ -O "$d" ] || exit 1
info=$(stat -c '%u %a' -- "$d" 2>/dev/null) || exit 1
set -- $info
if [ "$#" != 2 ] || [ "$1" != "$EUID" ] || [ "$2" != 600 ]; then
  exit 1
fi
"#;

pub(crate) const WATCHDOG_SCRIPT: &str = r#"d=$1; expiry=$2; s=$3; p=$4; expected=$5; delay=${6:-0}
group_live() {
  for path in /proc/[0-9]*/stat; do
    IFS= read -r line 2>/dev/null <"$path" || continue
    fields=${line##*) }; set -- $fields
    if [ "$1" != Z ] && [ "$3" = "$p" ] && [ "$4" = "$p" ]; then return 0; fi
  done
  return 1
}
if [ "$#" -gt 5 ]; then
  sleep "$delay" & timer=$!
  trap 'kill "$timer" 2>/dev/null; wait "$timer" 2>/dev/null' EXIT
  : >"$d/watchdog-ready"
  while kill -0 "$timer" 2>/dev/null; do
    group_live || exit 0
    sleep 0.05 || exit 1
  done
  wait "$timer" || exit 1
fi
IFS= read -r line <"/proc/$p/stat" || exit 1
fields=${line##*) }; set -- $fields
[ "$3" = "$p" ] && [ "$4" = "$p" ] || exit 1
shift 19
[ "$1" = "$expected" ] || exit 1
kill -s "$s" -- "-$p" 2>/dev/null || exit 1
n=0
while [ "$n" -lt 200 ]; do
  if ! group_live; then
    printf '%s %s %s\n' "$p" "$expected" "$expiry" >"$d/deadline-outcome.tmp" || exit 1
    mv -- "$d/deadline-outcome.tmp" "$d/deadline-outcome" || exit 1
    if [ ! -e "$d/exit" ]; then printf '137\n' >"$d/exit.tmp" && mv -- "$d/exit.tmp" "$d/exit"; fi
    exit 0
  fi
  sleep 0.01 || exit 1
  n=$((n+1))
done
exit 1
"#;

pub(crate) const ARM_SCRIPT: &str = r#"d=$1; expiry=$2; p=$3; expected=$4; delay=$5; watchdog=$6
for tool in bash setsid nohup sleep mv rm; do command -v "$tool" >/dev/null || exit 126; done
rm -f -- "$d/watchdog-ready" || exit 1
nohup setsid bash -c "$watchdog" bash "$d" "$expiry" KILL "$p" "$expected" "$delay" >/dev/null 2>&1 </dev/null &
n=0
while [ ! -e "$d/watchdog-ready" ] && [ "$n" -lt 200 ]; do sleep 0.01; n=$((n+1)); done
[ -e "$d/watchdog-ready" ]
"#;

pub(crate) const RELEASE_SCRIPT: &str = r#"d=$1; p=$2; expected=$3
IFS= read -r line <"/proc/$p/stat" || exit 1
fields=${line##*) }; set -- $fields
[ "$3" = "$p" ] && [ "$4" = "$p" ] || exit 1
shift 19
[ "$1" = "$expected" ] || exit 1
: >"$d/ready"
"#;
