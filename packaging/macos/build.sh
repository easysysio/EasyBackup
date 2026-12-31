#!/usr/bin/env bash
# Builds dist/EasyBackup-<version>-macos.pkg, for Apple silicon and Intel.
#
#   packaging/macos/build.sh [<arm64 binary> <x86_64 binary>]
#
# Without arguments it compiles the client first. Everything the package
# installs belongs to root, because the agent runs it as root.
#
# Signed only if CODESIGN_IDENTITY ("Developer ID Application: …") and
# INSTALLER_IDENTITY ("Developer ID Installer: …") are set.
set -euo pipefail
cd "$(dirname "$0")/../.."

version="$(packaging/version.sh)"
id=io.easysys.easybackup
minimum=11.0
if [[ $# -eq 2 ]]; then
  binaries=("$1" "$2")
else
  export MACOSX_DEPLOYMENT_TARGET="$minimum"
  binaries=()
  for target in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked -p easybackup --target "$target"
    binaries+=("target/$target/release/easybackup")
  done
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/root/Applications/EasyBackup.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/icon.iconset" dist

lipo -create "${binaries[@]}" -output "$app/Contents/MacOS/easybackup"
chmod 755 "$app/Contents/MacOS/easybackup"
for size in 16 32 128 256 512; do
  sips -z $size $size packaging/icon.png --out "$work/icon.iconset/icon_${size}x${size}.png" > /dev/null
  sips -z $((size * 2)) $((size * 2)) packaging/icon.png \
    --out "$work/icon.iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$work/icon.iconset" -o "$app/Contents/Resources/EasyBackup.icns"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$id</string>
  <key>CFBundleName</key><string>EasyBackup</string>
  <key>CFBundleExecutable</key><string>easybackup</string>
  <key>CFBundleIconFile</key><string>EasyBackup</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>$minimum</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$app"
else
  codesign --force --sign - "$app"
fi

# Without this, the installer would "update" any other copy of the app that it
# finds on the disk, instead of putting this one into /Applications.
pkgbuild --analyze --root "$work/root" "$work/components.plist" > /dev/null
plutil -replace 0.BundleIsRelocatable -bool NO "$work/components.plist"
pkgbuild --root "$work/root" --component-plist "$work/components.plist" \
  --scripts packaging/macos/scripts --identifier "$id" --version "$version" \
  --ownership recommended "$work/easybackup.pkg" > /dev/null
cat > "$work/distribution.xml" <<XML
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
  <title>EasyBackup $version</title>
  <conclusion file="conclusion.txt" mime-type="text/plain"/>
  <options customize="never" require-scripts="false" hostArchitectures="arm64,x86_64"/>
  <domains enable_localSystem="true" enable_currentUserHome="false" enable_anywhere="false"/>
  <volume-check><allowed-os-versions><os-version min="$minimum"/></allowed-os-versions></volume-check>
  <choices-outline><line choice="easybackup"/></choices-outline>
  <choice id="easybackup" title="EasyBackup"><pkg-ref id="$id"/></choice>
  <pkg-ref id="$id" version="$version">easybackup.pkg</pkg-ref>
</installer-gui-script>
XML
package="dist/EasyBackup-$version-macos.pkg"
sign=()
if [[ -n "${INSTALLER_IDENTITY:-}" ]]; then sign=(--sign "$INSTALLER_IDENTITY"); fi
productbuild --distribution "$work/distribution.xml" --package-path "$work" \
  --resources packaging/macos/resources \
  ${sign[@]+"${sign[@]}"} "$package" > /dev/null
echo "$package"
