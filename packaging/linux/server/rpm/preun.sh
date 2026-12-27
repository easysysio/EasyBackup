# The backups in /var/lib/easybackup are kept.
if [ "$1" -eq 0 ] && [ -d /run/systemd/system ]; then
    systemctl disable --now easybackup-server.service || true
fi
