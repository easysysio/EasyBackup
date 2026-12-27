#!/usr/bin/env bash
# Installs the agent as a real service and waits for it to make a backup.
# Meant for CI: it changes the machine it runs on.
set -euo pipefail

bin="$PWD/target/debug"
work="$(mktemp -d)"
# Linux runners have no user session for systemd, so test the system service
# there, which is what registering uses unless told otherwise.
if [ "$(uname)" = "Linux" ]; then
  client=(sudo "$bin/easybackup")
else
  client=("$bin/easybackup" --config "$work/client/config.json")
fi

mkdir "$work/files"
echo "hello" > "$work/files/hello.txt"
password="$(openssl rand -hex 16)"
"$bin/easybackup-server" --data "$work/data" user add admin --password-stdin <<< "$password"
fingerprint="$("$bin/easybackup-server" --data "$work/data" --fingerprint)"
"$bin/easybackup-server" --data "$work/data" --listen 127.0.0.1:18787 &
server=$!

cleanup() {
  "${client[@]}" agent status || true
  "${client[@]}" job list || true
  "${client[@]}" agent uninstall || true
  kill "$server" || true
}
trap cleanup EXIT

# The server may need a moment to start.
for _ in $(seq 20); do
  if curl -ks https://127.0.0.1:18787/v1/info > /dev/null; then break; fi
  sleep 0.5
done
"${client[@]}" register https://127.0.0.1:18787 --user admin --password-stdin \
  --fingerprint "$fingerprint" --name ci <<< "$password"
if [ "$(uname)" = "Linux" ]; then sudo test -s /etc/easybackup/config.json; fi
"${client[@]}" job add by-hand "$work/files" --schedule manual
"${client[@]}" job run by-hand
"${client[@]}" job add smoke "$work/files" --schedule hourly
"${client[@]}" agent install

for _ in $(seq 60); do
  if "${client[@]}" snapshots | grep -q smoke; then
    echo "the installed agent made a backup"
    exit 0
  fi
  sleep 1
done
echo "no backup appeared within a minute" >&2
exit 1
