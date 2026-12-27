# Lightweight Debian image providing only the test sshd + lrzsz (no Rust toolchain).
# Built and started by scripts/with-test-sshd.sh with ZZZTERM_TEST_SSH_DOCKER=1:
#   docker build -f scripts/sshd.Dockerfile -t zzzterm-test-sshd:latest .
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        lrzsz openssh-server openssl procps \
    && rm -rf /var/lib/apt/lists/*

# Test-only credentials inside this ephemeral, loopback-only container.
# Host key is generated inside the image (root-owned 0600) to avoid OpenSSH
# rejecting a host-owned key bind-mounted from the CI runner. Only public
# authorized_keys is mounted from the host by scripts/with-test-sshd.sh.
# SSH user is root so remote SFTP/ZMODEM writes to /tmp/zzzterm-zm-e2e created
# by the cargo test process on the host succeed.
RUN echo 'root:zzzterm-test-pw' | chpasswd \
    && ssh-keygen -q -t ed25519 -N '' -f /etc/ssh/ssh_host_test_ed25519_key \
    && mkdir -p /run/sshd /tmp/zzzterm-sshd \
    && chmod 755 /run/sshd \
    && cat > /etc/ssh/sshd_config.test <<'EOF'
Port 12222
ListenAddress 0.0.0.0
HostKey /etc/ssh/ssh_host_test_ed25519_key
PidFile /run/sshd.pid
AuthorizedKeysFile /tmp/zzzterm-sshd/authorized_keys
StrictModes no
UsePAM no
PermitRootLogin yes
PasswordAuthentication yes
KbdInteractiveAuthentication no
PermitEmptyPasswords no
PubkeyAuthentication yes
Subsystem sftp internal-sftp
EOF

CMD ["/usr/sbin/sshd", "-D", "-f", "/etc/ssh/sshd_config.test"]
