# After an upgrade, have a running agent use the new version. There is none before
# `easybackup agent install`, and systemctl would complain.
if [ "$1" -gt 1 ] && [ -d /run/systemd/system ] \
    && [ -e /etc/systemd/system/easybackup-agent.service ]; then
    systemctl try-restart easybackup-agent.service || true
fi
