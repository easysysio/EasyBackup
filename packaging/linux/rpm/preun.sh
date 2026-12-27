# The agent is installed by the program itself, so the package manager does not
# know about it. Leave one alone that runs some other copy of the program.
unit=/etc/systemd/system/easybackup-agent.service
if [ "$1" -eq 0 ] && grep -qs '"/usr/bin/easybackup"' "$unit"; then
    /usr/bin/easybackup --system agent uninstall || true
fi
