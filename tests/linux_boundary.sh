#!/usr/bin/env bash
# Linux leg of tests/test_daemon_boundary.py: the daemon on a Unix socket, as the runner's user,
# with a separate agent principal (nobody) that must not reach the key, the audit openings, the
# socket or the test's secrets. Also checks the key and audit ownership policy and restarts the
# daemon on the same socket path.
#
#   printf '%s\n%s\n' "$SEED" "$TOKEN" | linux_boundary.sh BINARY LAYER1_DIR OUT_DIR
#
# The test's throwaway key seed and runner token arrive on standard input, one per line. They
# stay in unexported shell variables, so no child process inherits them, and they never appear
# on a command line. Run as root with MEDVERIFY_RUNNER_USER set, or as the runner with
# passwordless sudo for `nobody`. The agent principal always starts with a cleared environment.
set -euo pipefail

binary=$1
layer1=$2
out=$3
repo=$(cd "$(dirname "$0")/.." && pwd)

fail() {
    printf 'linux_boundary: %s\n' "$*" >&2
    exit 1
}

IFS= read -r seed || true
IFS= read -r token || true
# A Windows caller's text-mode pipe ends lines with CR LF.
seed=${seed%$'\r'}
token=${token%$'\r'}
[ -n "$seed" ] && [ -n "$token" ] || fail "expected the key seed and runner token on standard input"

agent_path=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
if [ "$(id -u)" = 0 ]; then
    runner=${MEDVERIFY_RUNNER_USER:?}
    as_runner() { runuser -u "$runner" -- "$@"; }
    as_agent() { runuser -u nobody -- env -i PATH="$agent_path" "$@"; }
else
    as_runner() { "$@"; }
    as_agent() { sudo -n -u nobody -- env -i PATH="$agent_path" "$@"; }
fi

work=$(as_runner mktemp -d)
# A sticky drop directory where the agent principal can leave objects it owns.
drop=$(mktemp -d)
chmod 1777 "$drop"
pattern="^$binary --config $work/daemon.toml"
cleanup() {
    pkill -9 -f "$pattern" 2>/dev/null || true
    as_agent rm -rf "$drop/key" "$drop/audit" 2>/dev/null || true
    rm -rf "$work" "$drop"
}
trap cleanup EXIT

# The seed reaches the key file through a pipe from a shell builtin, never through argv.
printf '%s\n' "$seed" | as_runner sh -c 'umask 077 && cat > "$1"' sh "$work/signing.key"
as_runner sh -c 'cat > "$1"' sh "$work/daemon.toml" <<CONFIG
listen = "unix:$work/daemon.sock"
signing_key = "file:$work/signing.key"
quarter = "2026q4"
runner_token_sha256 = "$(printf %s "$token" | sha256sum | cut -c1-64)"
index_dir = "$layer1/2026q4"
icd10_set = "$layer1/icd10cm-FY2027.bin"
audit_dir = "$work/audit"
CONFIG

start() {
    as_runner "$binary" --config "$work/daemon.toml" > "$work/$1.out" 2>&1 &
    for _ in $(seq 1 300); do
        grep -q 'listening on unix:' "$work/$1.out" 2>/dev/null && return 0
        sleep 0.1
    done
    cat "$work/$1.out" >&2
    fail "daemon did not start ($1)"
}

probe() {
    printf '%s' "$token" | as_runner python3 "$repo/tests/daemon_probe.py" --unix "$work/daemon.sock" \
        --token-stdin --run run-linux "$@"
}

# A configuration that differs from the main one in a single setting.
variant() {
    local name=$1 key=$2 value=$3
    as_runner sh -c 'sed "s|^$2 = .*|$2 = \"$3\"|" "$1/daemon.toml" > "$1/$4.toml"' \
        sh "$work" "$key" "$value" "$name"
    printf '%s' "$work/$name.toml"
}

# A key readable by the group is refused before anything is served.
chmod 640 "$work/signing.key"
if as_runner "$binary" --config "$work/daemon.toml" > "$work/refused.out" 2>&1; then
    fail "a group-readable key was accepted"
fi
grep -q 'must not be readable by group or others' "$work/refused.out" || fail "wrong key refusal"
chmod 600 "$work/signing.key"

# A private key file or audit directory that belongs to another account is refused as well:
# the agent principal makes each one, with mode 0600 or 0700, in the sticky drop directory.
as_agent sh -c 'umask 077 && printf "%s\n" 0000000000000000000000000000000000000000000000000000000000000000 > "$1"' \
    sh "$drop/key"
as_agent mkdir -m 700 "$drop/audit"
config=$(variant foreign-key signing_key "file:$drop/key")
if as_runner "$binary" check-config --config "$config" > "$work/foreign-key.out" 2>&1; then
    fail "a key file owned by another account was accepted"
fi
grep -q "the signing key file must be owned by the daemon's user" "$work/foreign-key.out" \
    || fail "wrong foreign key refusal: $(cat "$work/foreign-key.out")"
config=$(variant foreign-audit audit_dir "$drop/audit")
if as_runner "$binary" check-config --config "$config" > "$work/foreign-audit.out" 2>&1; then
    fail "an audit directory owned by another account was accepted"
fi
grep -q "the audit directory must be owned by the daemon's user" "$work/foreign-audit.out" \
    || fail "wrong foreign audit refusal: $(cat "$work/foreign-audit.out")"

start first
test "$(stat -c %a "$work/daemon.sock")" = 600 || fail "socket mode"
test "$(stat -c %a "$work/audit")" = 700 || fail "audit directory mode"
probe > "$work/summary.json"
# Each verdict is one published directory holding its receipt and opening.
records=("$work"/audit/*/)
test "${#records[@]}" -ge 2 || fail "expected published records"
for record in "${records[@]}"; do
    test "$(stat -c %a "$record")" = 700 || fail "record directory mode $record"
    for file in receipt.cose opening.json; do
        test "$(stat -c %a "$record$file")" = 600 || fail "audit file mode $record$file"
    done
done

# The agent principal reaches none of the key, the openings or the socket. Each refusal must
# be a permission denial, and the same principal can read an ordinary world-readable file.
denied() {
    local output
    if output=$(as_agent "$@" 2>&1); then
        fail "the agent principal was allowed: $*"
    fi
    grep -qi 'permission denied' <<< "$output" || fail "refused for another reason: $* ($output)"
}
public=$(mktemp)
chmod 644 "$public"
as_agent cat "$public" > /dev/null || fail "the agent principal cannot run commands"
rm -f "$public"
record=${records[0]}
denied cat "$work/signing.key"
denied cat "${record}opening.json"
denied cat "${record}receipt.cose"
denied ls "$work/audit"
denied ls "$record"
denied python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1])' \
    "$work/daemon.sock"

# Nor does it hold the test's secrets: not in its environment, and not on the command line of
# any process it can see, the serving daemon's included.
agent_environment=$(as_agent env)
case $agent_environment in
    *MEDVERIFY_TEST*) fail "the agent environment names a test secret" ;;
    *"$seed"*) fail "the agent environment holds the key seed" ;;
    *"$token"*) fail "the agent environment holds the runner token" ;;
esac
case $agent_environment in
    "PATH=$agent_path") ;;
    *) fail "the agent environment was not cleared: $agent_environment" ;;
esac
command_lines=$(as_agent sh -c 'for f in /proc/[0-9]*/cmdline; do tr "\0" " " < "$f" 2>/dev/null; echo; done')
case $command_lines in
    *"$seed"*) fail "a command line carries the key seed" ;;
    *"$token"*) fail "a command line carries the runner token" ;;
    # The scan is only evidence if the agent can see other users' command lines at all.
    *"$work/daemon.toml"*) ;;
    *) fail "the agent principal cannot see the daemon's command line, so the scan proves nothing" ;;
esac
pgrep -f "$pattern" > /dev/null || fail "the daemon was not serving during the secret checks"

# A second daemon refuses a socket that is still served.
if as_runner "$binary" --config "$work/daemon.toml" > "$work/second.out" 2>&1; then
    fail "a second daemon took over a live socket"
fi
grep -q 'another process is serving on the socket' "$work/second.out" || fail "wrong live-socket refusal"

# After an abrupt exit the stale socket stays behind; the next start reuses the path.
pkill -9 -f "$pattern"
for _ in $(seq 1 100); do pgrep -f "$pattern" > /dev/null || break; sleep 0.1; done
pgrep -f "$pattern" > /dev/null && fail "daemon did not exit"
test -S "$work/daemon.sock" || fail "expected a stale socket"
start restarted
probe --health-only > /dev/null

for record in "${records[@]}"; do
    id=$(basename "$record")
    mkdir -p "$out/audit/$id"
    cp "${record}receipt.cose" "$out/audit/$id/receipt.cose"
done
cp "$work/summary.json" "$out/summary.json"
head -n 1 "$work/first.out" | sed 's/^medverify-daemon public key //' > "$out/public.key"
printf 'linux boundary passed\n'
