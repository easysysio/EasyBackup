# After an upgrade, have a running agent use the new version.
if [ "$1" -gt 1 ] && [ -d /run/systemd/system ]; then
    systemctl try-restart easybackup-agent.service || true
fi
