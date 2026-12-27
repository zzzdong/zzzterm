#!/usr/bin/env bash
# Starts a real OpenSSH sshd (with working devpts PTYs and SFTP subsystem) on 127.0.0.1:$PORT
# inside a docker/podman container built from scripts/sshd.Dockerfile, then runs the
# given command in the normal environment.
#
# Only docker/podman container mode is supported (no root-host sshd, no unshare
# namespaces). The container runs as root; the e2e tests therefore default to user
# `root`, which is the only account inside the image.
#
# Usage:
#   docker build -f scripts/sshd.Dockerfile -t zzzterm-test-sshd:latest .
#   ZZZTERM_TEST_SSH_DOCKER=1 ./scripts/with-test-sshd.sh cargo test --locked
#
# The script auto-detects `docker` (preferred) or `podman`. `ZZZTERM_TEST_SSH_IMAGE`
# overrides the image name; if the image is not present locally it is built from
# scripts/sshd.Dockerfile. Public authorized_keys is mounted read-only, and the SFTP
# / ZMODEM fixture roots are bind-mounted read-write so host-side test binaries and
# the container sshd share the same paths.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export ZZZTERM_TEST_SSH_PORT="${ZZZTERM_TEST_SSH_PORT:-12222}"
export PORT="$ZZZTERM_TEST_SSH_PORT"
DIR=/tmp/zzzterm-sshd

"$ROOT_DIR/scripts/test-sshd-setup.sh" >/dev/null

# Detect an available container engine (docker preferred, podman accepted).
if command -v docker >/dev/null 2>&1; then
    CONTAINER_ENGINE=docker
elif command -v podman >/dev/null 2>&1; then
    CONTAINER_ENGINE=podman
else
    echo "neither docker nor podman is installed; install one to run container e2e tests" >&2
    exit 1
fi

if [ "${ZZZTERM_TEST_SSH_DOCKER:-0}" != "1" ]; then
    echo "set ZZZTERM_TEST_SSH_DOCKER=1 to run e2e tests against a docker/podman sshd container" >&2
    exit 1
fi

IMAGE="${ZZZTERM_TEST_SSH_IMAGE:-zzzterm-test-sshd:latest}"

# Build the image locally if it is not already available (`image inspect` works on both
# docker and podman; `image exists` is podman-only).
if ! "$CONTAINER_ENGINE" image inspect "$IMAGE" >/dev/null 2>&1; then
    "$CONTAINER_ENGINE" build -f "$ROOT_DIR/scripts/sshd.Dockerfile" -t "$IMAGE" "$ROOT_DIR" >/dev/null
fi

CONTAINER="zzzterm-test-sshd-$$"
# Mount only public authorized_keys read-only; sshd generates its own root-owned
# host key in the image and is published on host loopback only.
# Fixture directories populated by the host test binaries (sftp/zmodem e2e) are
# bind-mounted read-write into the container so the remote sshd sees them and
# uploads/downloads are visible on both sides.
FIXTURE_DIRS="${ZZZTERM_TEST_SSH_FIXTURE_DIRS:-/tmp/zzzterm-sftp-e2e /tmp/zzzterm-zm-e2e}"
MOUNT_ARGS=()
for d in $FIXTURE_DIRS; do
    mkdir -p "$d"
    MOUNT_ARGS+=(-v "$d:$d:rw")
done
"$CONTAINER_ENGINE" run -d --rm --name "$CONTAINER" \
    -p "127.0.0.1:$PORT:12222" \
    -v "$DIR/authorized_keys:/tmp/zzzterm-sshd/authorized_keys:ro" \
    "${MOUNT_ARGS[@]}" \
    "$IMAGE" >/dev/null
cleanup() {
    "$CONTAINER_ENGINE" stop "$CONTAINER" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

export ZZZTERM_TEST_SSH_HOST=127.0.0.1
export ZZZTERM_TEST_SSH_PORT="$PORT"
export ZZZTERM_TEST_SSH_USER=root
export ZZZTERM_TEST_SSH_PASSWORD="${ZZZTERM_TEST_SSH_PASSWORD:-zzzterm-test-pw}"
export ZZZTERM_TEST_SSH_KEY="$DIR/client_key"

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
sys.exit('sshd failed to listen on 127.0.0.1:' + str(port) + ' (see container logs)')
"

"$@"
