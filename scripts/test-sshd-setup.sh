#!/usr/bin/env bash
# One-time (idempotent) setup of a local OpenSSH test server under /tmp/zzzterm-sshd:
# host/client keys, sshd_config (key auth + internal-sftp), and helpers for sandboxes
# where rootless user namespaces map only a single UID and forbid setgroups/chown.
set -euo pipefail

DIR=/tmp/zzzterm-sshd
mkdir -p "$DIR/empty.sshd"
chmod 700 "$DIR"
chmod 755 "$DIR/empty.sshd"

if [ ! -f "$DIR/ssh_host_ed25519_key" ]; then
    ssh-keygen -q -t ed25519 -N '' -f "$DIR/ssh_host_ed25519_key"
fi
if [ ! -f "$DIR/client_key" ]; then
    ssh-keygen -q -t ed25519 -N '' -f "$DIR/client_key"
fi
if [ ! -f "$DIR/encrypted_key" ]; then
    ssh-keygen -q -t ed25519 -N 'keypass123' -f "$DIR/encrypted_key"
fi
cat "$DIR/client_key.pub" "$DIR/encrypted_key.pub" > "$DIR/authorized_keys"
chmod 600 "$DIR/ssh_host_ed25519_key" "$DIR/client_key" "$DIR/encrypted_key"

PORT="${ZZZTERM_TEST_SSH_PORT:-12222}"
cat > "$DIR/sshd_config" <<EOF
Port $PORT
ListenAddress 127.0.0.1
HostKey $DIR/ssh_host_ed25519_key
PidFile $DIR/sshd.pid
AuthorizedKeysFile $DIR/authorized_keys
StrictModes no
UsePAM no
PermitRootLogin yes
PasswordAuthentication yes
KbdInteractiveAuthentication no
PermitEmptyPasswords no
PubkeyAuthentication yes
Subsystem sftp internal-sftp
EOF

cat > "$DIR/shim.c" <<'EOF'
#define _GNU_SOURCE
#include <sys/types.h>
#include <fcntl.h>
#include <errno.h>
#include <grp.h>
#include <unistd.h>

// Test-only shim for OpenSSH running inside an unprivileged user namespace that maps
// only a single UID/GID and denies setgroups(2). We keep real kernel credentials untouched
// (the process stays the invoking user) and emulate userspace uid/gid transitions for sshd's
// privilege-drop self-checks.
static uid_t f_uid = 0, f_euid = 0;
static gid_t f_gid = 0, f_egid = 0;
static int dropped_uid = 0, dropped_gid = 0;

uid_t getuid(void) { return f_uid; }
uid_t geteuid(void) { return f_euid; }
gid_t getgid(void) { return f_gid; }
gid_t getegid(void) { return f_egid; }

int setresuid(uid_t r, uid_t e, uid_t s) {
    (void)s;
    if (dropped_uid && (r == 0 || e == 0)) { errno = EPERM; return -1; }
    if (r != (uid_t)-1) f_uid = r;
    if (e != (uid_t)-1) f_euid = e;
    if (r != 0 && r != (uid_t)-1) dropped_uid = 1;
    return 0;
}
int setreuid(uid_t r, uid_t e) { return setresuid(r, e, (uid_t)-1); }
int seteuid(uid_t e) { return setresuid((uid_t)-1, e, (uid_t)-1); }
int setuid(uid_t u) { return setresuid(u, u, u); }

int setresgid(gid_t r, gid_t e, gid_t s) {
    (void)s;
    if (dropped_gid && (r == 0 || e == 0)) { errno = EPERM; return -1; }
    if (r != (gid_t)-1) f_gid = r;
    if (e != (gid_t)-1) f_egid = e;
    if (r != 0 && r != (gid_t)-1) dropped_gid = 1;
    return 0;
}
int setregid(gid_t r, gid_t e) { return setresgid(r, e, (gid_t)-1); }
int setegid(gid_t e) { return setresgid((gid_t)-1, e, (gid_t)-1); }
int setgid(gid_t g) { return setresgid(g, g, g); }

int setgroups(size_t size, const gid_t *list) { (void)size; (void)list; return 0; }
int initgroups(const char *user, gid_t group) { (void)user; (void)group; return 0; }

int chown(const char *path, uid_t owner, gid_t group) { (void)path; (void)owner; (void)group; return 0; }
int lchown(const char *path, uid_t owner, gid_t group) { (void)path; (void)owner; (void)group; return 0; }
int fchown(int fd, uid_t owner, gid_t group) { (void)fd; (void)owner; (void)group; return 0; }
int fchownat(int dirfd, const char *path, uid_t owner, gid_t group, int flags) { (void)dirfd; (void)path; (void)owner; (void)group; (void)flags; return 0; }
EOF
cc -shared -fPIC -O2 -o "$DIR/shim.so" "$DIR/shim.c"

USER_NAME="${USER:-$(id -un)}"
USER_HOME="$HOME"
TEST_PW="${ZZZTERM_TEST_SSH_PASSWORD:-zzzterm-test-pw}"
HASH="$(openssl passwd -6 -salt zzzSalt123 "$TEST_PW")"
awk -F: -v OFS=: -v u="$USER_NAME" -v h="$HASH" -v home="$USER_HOME" '
    $1==u { $2=h; $3=1001; $4=1001; $6=home; $7="/bin/bash" }
    $1=="sshd" { $3=1002; $4=1002 }
    { print }
' /etc/passwd > "$DIR/passwd"
if ! grep -q "^${USER_NAME}:" "$DIR/passwd"; then
    echo "${USER_NAME}:${HASH}:1001:1001:${USER_NAME}:${USER_HOME}:/bin/bash" >> "$DIR/passwd"
fi
printf '%s\n' "${USER_NAME}:${HASH}:20000:0:99999:7:::" "sshd:!:20000:0:99999:7:::" > "$DIR/shadow"
chmod 600 "$DIR/shadow"
if grep -q "^sshd:" /etc/passwd; then
    sed -E "s/^sshd:([^:]*):[^:]*:[^:]*:/sshd:\1:1002:1002:/" "$DIR/passwd" -i
else
    echo "sshd:x:1002:1002:sshd:$DIR/empty.sshd:/usr/sbin/nologin" >> "$DIR/passwd"
fi
sed -E "s#^${USER_NAME}:([^:]*):[^:]*:#${USER_NAME}:\1:1001:#; s#,${USER_NAME}##g" /etc/group > "$DIR/group"
if ! grep -q "^${USER_NAME}:" "$DIR/group"; then
    echo "${USER_NAME}:x:1001:" >> "$DIR/group"
fi
if ! grep -q "^sshd:" "$DIR/group"; then
    echo "sshd:x:1002:" >> "$DIR/group"
fi

echo "test sshd configured on 127.0.0.1:$PORT (user ${USER_NAME}, key $DIR/client_key)"
