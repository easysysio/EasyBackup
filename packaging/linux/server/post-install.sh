#!/bin/sh
# Installed as /usr/lib/easybackup-server/post-install, and run by the .deb and
# the .rpm after a first install (`first`) and after an upgrade (`upgrade`).
set -e

account=easybackup
unit=easybackup-server.service

if ! getent group "$account" > /dev/null; then
    groupadd --system "$account"
fi
if ! getent passwd "$account" > /dev/null; then
    # No login. The path differs between distributions.
    shell=/usr/sbin/nologin
    [ -x "$shell" ] || shell=/sbin/nologin
    [ -x "$shell" ] || shell=/bin/false
    # systemd makes the data directory, /var/lib/easybackup.
    useradd --system --gid "$account" --home-dir /var/lib/easybackup --no-create-home \
        --shell "$shell" --comment "EasyBackup server" "$account"
fi

# In a container or an image being built, nothing can be started.
[ -d /run/systemd/system ] || exit 0
systemctl daemon-reload || true

if [ "$1" = upgrade ]; then
    # Only if it is running: one that was stopped on purpose stays stopped.
    systemctl try-restart "$unit" || true
    exit 0
fi

# Failing here would leave the package half installed, for a reason that the
# package manager cannot fix, such as a port that is taken. That shows only after
# a moment, when systemd has already called it started.
systemctl enable --now "$unit" || true
sleep 1
if ! systemctl is-active --quiet "$unit"; then
    echo "easybackup-server did not start. See: journalctl -u $unit" >&2
elif [ -e /var/lib/easybackup/auth/credentials.json ]; then
    echo "The EasyBackup server is running, with the backups and accounts it had before."
else
    cat <<'EOF'

The EasyBackup server is running. Create its administrator account now, at

    https://<this machine>:8787

Until then, anybody who can reach this machine can create it. The browser warns
about the certificate the first time, because the server made its own.

EOF
fi
