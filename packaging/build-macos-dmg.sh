#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "Usage: $0 <tag> <target>" >&2
  exit 1
fi

TAG="$1"
TARGET="$2"
VERSION="${TAG#v}"

STAGE_DIR="target/dist/macos-stage"
APP_DIR="${STAGE_DIR}/Rivetline.app"
DMG_PATH="target/dist/Rivetline-${TAG}-${TARGET}.dmg"

rm -rf "${STAGE_DIR}" target/dist/Rivetline-*.dmg
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

cp target/release/rivetline "${APP_DIR}/Contents/MacOS/rivetline"
cp target/release/rivetline-cli "${APP_DIR}/Contents/MacOS/rivetline-cli"
chmod +x "${APP_DIR}/Contents/MacOS/rivetline" "${APP_DIR}/Contents/MacOS/rivetline-cli"

cp assets/icon/rivetline.icns "${APP_DIR}/Contents/Resources/rivetline.icns"
cp README.md LICENSE-MIT LICENSE-APACHE "${APP_DIR}/Contents/Resources/"

cat > "${APP_DIR}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Rivetline</string>
  <key>CFBundleDisplayName</key>
  <string>Rivetline</string>
  <key>CFBundleIdentifier</key>
  <string>com.rivetline.app</string>
  <key>CFBundleExecutable</key>
  <string>rivetline</string>
  <key>CFBundleIconFile</key>
  <string>rivetline.icns</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>AppFullVersion</key>
  <string>${VERSION}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
</dict>
</plist>
EOF

ln -s /Applications "${STAGE_DIR}/Applications"

hdiutil create \
  -volname "Rivetline ${VERSION}" \
  -srcfolder "${STAGE_DIR}" \
  -ov \
  -format UDZO \
  "${DMG_PATH}"

echo "${DMG_PATH}"
