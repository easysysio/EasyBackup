#!/usr/bin/env bash
# Installs the agent as a real service and waits for it to make a backup.
# Meant for CI: it changes the machine it runs on.
set -euo pipefail

bin="$PWD/target/debug"
work="$(mktemp -d)"
client=("$bin/easybackup")
# Linux runners have no user session for systemd, so test the system service.
if [ "$(uname)" = "Linux" ]; then client=(sudo "$bin/easybackup" --system); fi

mkdir "$work/files"
echo "hello" > "$work/files/hello.txt"
token="$("$bin/easybackup-server" --data "$work/data" client add ci)"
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

"${client[@]}" config set --server https://127.0.0.1:18787 --token "$token" --repo ci
"${client[@]}" trust --fingerprint "$fingerprint"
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
