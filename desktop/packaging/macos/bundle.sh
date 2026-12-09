#!/bin/bash
# Builds Slackline.app for Apple Silicon and packs it for a release.
#
#   desktop/packaging/macos/bundle.sh <version> [output-directory]
#
# The app and the command line tool are built in release mode, put in an app bundle
# that declares macOS 27.0.1 as its oldest system, and zipped with the bundle intact.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=${1:?usage: bundle.sh <version> [output-directory]}
out=${2:-dist}
here=$(cd "$(dirname "$0")" && pwd)

cd "$root"
export MACOSX_DEPLOYMENT_TARGET=27.0.1
# The binaries report the release version that is being packaged.
export SLACKLINE_VERSION="v$version"
cargo build --release --locked -p slackline-app -p slackline-cli

app="$out/Slackline.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

cp target/release/slackline-app "$app/Contents/MacOS/slackline-app"
# The window starts the daemon from here when none is running.
cp target/release/slackline-desktop "$app/Contents/MacOS/slackline-desktop"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>slackline-app</string>
    <key>CFBundleIdentifier</key>
    <string>app.slackline.desktop</string>
    <key>CFBundleName</key>
    <string>Slackline</string>
    <key>CFBundleDisplayName</key>
    <string>Slackline</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>LSMinimumSystemVersion</key>
    <string>27.0.1</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticTermination</key>
    <true/>
    <key>NSMicrophoneUsageDescription</key>
    <string>Slackline uses the microphone only when you hold the key that records a voice message.</string>
    <key>NSUserNotificationUsageDescription</key>
    <string>Slackline shows a banner when a message needs you.</string>
</dict>
</plist>
PLIST

# The icon set the system asks for, made from the one drawing.
iconset=$(mktemp -d)/AppIcon.iconset
mkdir -p "$iconset"
for points in 16 32 128 256 512; do
    pixels=$((points * 2))
    sips -z "$points" "$points" "$here/icon.png" --out "$iconset/icon_${points}x${points}.png" >/dev/null
    sips -z "$pixels" "$pixels" "$here/icon.png" --out "$iconset/icon_${points}x${points}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$iconset")"

plutil -lint "$app/Contents/Info.plist" >/dev/null
test -x "$app/Contents/MacOS/slackline-app"
test -x "$app/Contents/MacOS/slackline-desktop"

archive="$out/slackline-desktop_${version}_darwin_arm64.zip"
rm -f "$archive"
ditto -c -k --keepParent "$app" "$archive"
unzip -tq "$archive" >/dev/null
echo "$archive"
