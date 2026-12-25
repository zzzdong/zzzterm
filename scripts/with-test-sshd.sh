#!/usr/bin/env bash
# Starts a real OpenSSH sshd (with working devpts PTYs and SFTP subsystem) on 127.0.0.1:$PORT
# and runs the given command in the normal environment (shared loopback).
#
# Why a user+mount namespace: in this container a tmpfs over /dev hides /dev/pts and
# /dev/ptmx, so openpty() fails with ENOENT. Mounting a fresh devpts inside an unprivileged
# user+mount namespace gives sshd real kernel PTYs without touching host /dev or root.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export ZZZTERM_TEST_SSH_PORT="${ZZZTERM_TEST_SSH_PORT:-12222}"
export PORT="$ZZZTERM_TEST_SSH_PORT"
DIR=/tmp/zzzterm-sshd

"$ROOT_DIR/scripts/test-sshd-setup.sh" >/dev/null

# If sshd is already reachable on the target port, just run the command directly.
if python3 -c "import socket,sys; s=socket.socket(); sys.exit(0 if s.connect_ex(('127.0.0.1',$PORT))==0 else 1)" 2>/dev/null; then
    exec "$@"
fi

UNSHARE_SCRIPT=$(cat <<'EOF'
set -e
mount --make-rprivate /
mkdir -p /dev/pts
mount -t devpts -o rw,nosuid,noexec,mode=666,ptmxmode=0666 devpts /dev/pts
ln -sf /dev/pts/ptmx /dev/ptmx
mount --bind /tmp/zzzterm-sshd/empty.sshd /usr/share/empty.sshd
mount --bind /tmp/zzzterm-sshd/passwd /etc/passwd
mount --bind /tmp/zzzterm-sshd/group /etc/group
mount --bind /tmp/zzzterm-sshd/shadow /etc/shadow
mount -t tmpfs tmpfs /run
mkdir -p /run/sshd
chmod 755 /run/sshd
exec env LD_PRELOAD=/tmp/zzzterm-sshd/shim.so \
    /usr/sbin/sshd -D -f /tmp/zzzterm-sshd/sshd_config -p "$PORT" -E /tmp/zzzterm-sshd/ns-sshd.log
EOF
)

unshare -rm bash -c "$UNSHARE_SCRIPT" &
NS_PID=$!
cleanup() {
    kill "$NS_PID" 2>/dev/null || true
    wait "$NS_PID" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

python3 -c "
import socket, time, sys
port = int('$PORT')
for _ in range(60):
    s = socket.socket()
    try:
        s.connect(('127.0.0.1', port))
        s.close()
        sys.exit(0)
    except OSError:
        time.sleep(0.1)
    finally:
        s.close()
sys.exit('sshd failed to listen on 127.0.0.1:' + str(port))
"

"$@"
