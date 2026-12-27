if [ "$1" -gt 1 ]; then
    /usr/lib/easybackup-server/post-install upgrade
else
    /usr/lib/easybackup-server/post-install first
fi
