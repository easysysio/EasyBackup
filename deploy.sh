#!/bin/sh
# Build the EasyBackup website and publish it to easybackup.easysys.io.
#
# Mirrors EasyVault/deploy-docs.sh and EasyDecoy/deploy-docs.sh: pull, build with
# mkdocs, replace what is served. Run it on the host that serves the site; the
# web server's easybackup.easysys.io vhost should point at the target directory.
# EasySys-web/deploy-all.sh finds it too.
#
# Usage: ./deploy.sh [TARGET]    (default /var/www/easybackup)
set -e

TARGET=${1:-/var/www/easybackup}
TARGET=${TARGET%/}
# Before changing directory below.
case "$TARGET" in
  /*|"") ;;
  *) TARGET=$PWD/$TARGET ;;
esac

# The target is removed wholesale below, so refuse anything that isn't a
# dedicated directory.
case "$TARGET" in
  ""|/var|/var/www|*/.|*/..) echo "Refusing to deploy over ${TARGET:-/}" >&2; exit 1 ;;
esac

cd "$(dirname "$0")"

echo "Building the EasyBackup website"
git pull
# Built before the old site is touched: a failed build leaves the live site up.
mkdocs build --strict

# Copied next to it first, so that a full disk leaves the live site up too.
rm -rf "$TARGET.new"
cp -r site "$TARGET.new"
rm -rf "$TARGET"
mv "$TARGET.new" "$TARGET"
echo "Deployed to $TARGET"
