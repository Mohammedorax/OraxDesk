#!/usr/bin/env bash
set -euo pipefail

mode=$1
version=0.31.11
base="https://github.com/Mohammedorax/OraxDesk/releases/download/$version"
output="$RUNNER_TEMP/acceptance-output"
download="$RUNNER_TEMP/public-release"
image_python="$RUNNER_TEMP/image-check/bin/python"
expected_arch="${EXPECTED_ARCH:-}"
mkdir -p "$download"

case "$mode" in
  dmg) name="OraxDesk_${version}_universal.dmg" ;;
  deb) name="OraxDesk_${version}_amd64.deb" ;;
  appimage) name="OraxDesk_${version}_amd64.AppImage" ;;
  rpm) name="OraxDesk-0.31.11-1.x86_64.rpm" ;;
  *) exit 2 ;;
esac
asset="$download/$name"
for file in "$name" SHA256SUMS.txt; do
  curl --fail --location --silent --show-error --retry 4 --retry-all-errors \
    --connect-timeout 20 --max-time 120 "$base/$file" --output "$download/$file"
done
(
  cd "$download"
  awk -v wanted="$name" '$2 == wanted || $2 == "*"wanted {print; n++} END {if (n != 1) exit 1}' \
    SHA256SUMS.txt > selected.sha256
  cat selected.sha256
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c selected.sha256
  else
    shasum -a 256 -c selected.sha256
  fi
)
uname -sm

fixture_pid=
display_pid=
app_pid=
mount=
cleanup() {
  local status=$?
  trap - EXIT
  if [[ "$mode" == dmg ]]; then
    pkill -x deskvncviewer 2>/dev/null || true
    if [[ -n "$mount" ]]; then hdiutil detach "$mount" || true; fi
  fi
  for pid in "$app_pid" "$display_pid" "$fixture_pid"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi
  done
  if (( status != 0 )); then
    for log in app.log fixture.log xvfb.log; do
      if [[ -f "$output/$log" ]]; then tail -60 "$output/$log"; fi
    done
    if [[ -n "$dvv" && -x "$dvv" ]]; then "$dvv" doctor || true; fi
  fi
  exit "$status"
}
dvv=
trap cleanup EXIT

if [[ "$mode" == dmg ]]; then
  sw_vers
  hdiutil verify "$asset"
  mount="$RUNNER_TEMP/oraxdesk-dmg"
  mkdir "$mount"
  hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$asset"
  app=/Applications/OraxDesk.app
  test ! -e "$app"
  sudo ditto "$mount/OraxDesk.app" "$app"
  hdiutil detach "$mount"
  mount=
  codesign --verify --deep --strict --verbose=2 "$app"
  codesign -dv --verbose=2 "$app" 2>&1 | tee "$output/codesign.txt"
  lipo -archs "$app/Contents/MacOS/deskvncviewer" | tee "$output/bundle-architectures.txt"
  if [[ -n "$expected_arch" ]]; then
    test "$(uname -m)" = "$expected_arch"
    lipo "$app/Contents/MacOS/deskvncviewer" -verify_arch "$expected_arch"
    lipo "$app/Contents/MacOS/dvv" -verify_arch "$expected_arch"
    echo "PASS: running on $expected_arch macOS hardware"
  fi
  installed_version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
  gatekeeper_status=0
  spctl --assess --type execute --verbose=4 "$app" > "$output/gatekeeper.txt" 2>&1 || gatekeeper_status=$?
  cat "$output/gatekeeper.txt"
  echo "Gatekeeper assessment exit: $gatekeeper_status" | tee -a "$output/gatekeeper.txt"
  data="$HOME/Library/Application Support/com.deskvncviewer.desktop"
  dvv="$app/Contents/MacOS/dvv"
  start_app() { open -a "$app"; }
  stop_app() { pkill -TERM -x deskvncviewer; }
  app_running() { pgrep -x deskvncviewer >/dev/null; }
elif [[ "$mode" == rpm ]]; then
  cat /etc/os-release
  test "$(uname -m)" = x86_64
  rpm_package=$(rpm -qp --qf '%{NAME}' "$asset")
  dnf install -y "$asset" xorg-x11-server-Xvfb xdpyinfo dbus-daemon xorg-x11-xauth shadow-utils
  installed_version=$(rpm -q --qf '%{VERSION}' "$rpm_package")
  rpm -ql "$rpm_package" | tee "$output/package-files.txt"
  app=/usr/bin/deskvncviewer
  dvv=/usr/bin/dvv
  ldd "$app" > "$output/runtime-libraries.txt"
  if grep 'not found' "$output/runtime-libraries.txt"; then exit 1; fi
  test ! -e "$RUNNER_TEMP/acceptance-home"
  useradd --create-home --home-dir "$RUNNER_TEMP/acceptance-home" acceptance
  export HOME="$RUNNER_TEMP/acceptance-home"
  export ACCEPTANCE_HOME="$HOME"
  chown acceptance "$output"
  dvv="$RUNNER_TEMP/dvv-as-acceptance"
  cat > "$dvv" <<'WRAPPER'
#!/usr/bin/env bash
exec runuser -u acceptance -- env HOME="$ACCEPTANCE_HOME" USER=acceptance /usr/bin/dvv "$@"
WRAPPER
  chmod +x "$dvv"
  data="$HOME/.local/share/com.deskvncviewer.desktop"
  export DISPLAY=:92 WEBKIT_DISABLE_DMABUF_RENDERER=1
  Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp >"$output/xvfb.log" 2>&1 &
  display_pid=$!
  start_app() {
    runuser -u acceptance -- env HOME="$HOME" USER=acceptance DISPLAY="$DISPLAY" WEBKIT_DISABLE_DMABUF_RENDERER=1 dbus-run-session -- "$app" >>"$output/app.log" 2>&1 &
    app_pid=$!
  }
  stop_app() { pkill -TERM -x deskvncviewer; }
  app_running() { pgrep -x deskvncviewer >/dev/null; }
else
  cat /etc/os-release
  mirror="$RUNNER_TEMP/oraxdesk-ubuntu-sources.list"
  cat > "$mirror" <<'APT'
deb https://archive.ubuntu.com/ubuntu/ noble main universe restricted multiverse
deb https://archive.ubuntu.com/ubuntu/ noble-updates main universe restricted multiverse
deb https://security.ubuntu.com/ubuntu/ noble-security main universe restricted multiverse
APT
  apt=(sudo apt-get -o "Dir::Etc::sourcelist=$mirror" -o Dir::Etc::sourceparts=- \
    -o Acquire::ForceIPv4=true -o Acquire::https::Timeout=20 -o Acquire::Retries=2)
  "${apt[@]}" -o APT::Update::Error-Mode=any update
  if [[ "$mode" == deb ]]; then
    "${apt[@]}" install -y "$asset" xvfb xauth x11-utils dbus-x11
    package=$(dpkg-deb --field "$asset" Package)
    installed_version=$(dpkg-query -W -f='${Version}' "$package")
    dpkg -L "$package" | tee "$output/package-files.txt"
    app=/usr/bin/deskvncviewer
    dvv=/usr/bin/dvv
    ldd "$app" > "$output/runtime-libraries.txt"
    if grep 'not found' "$output/runtime-libraries.txt"; then exit 1; fi
  else
    "${apt[@]}" install -y xvfb xauth x11-utils dbus-x11 libfuse2t64 libwebkit2gtk-4.1-0
    chmod +x "$asset"
    app="$asset"
    dvv="$HOME/.local/share/OraxDesk/bin/dvv"
    installed_version=$(sed -E 's/^OraxDesk_([^_]+)_.*$/\1/' <<<"$name")
    if [[ -r /dev/fuse && -w /dev/fuse ]]; then
      echo 'AppImage mode: FUSE'
    else
      export APPIMAGE_EXTRACT_AND_RUN=1
      echo 'AppImage mode: extract and run (FUSE device unavailable)'
    fi
  fi
  data="$HOME/.local/share/com.deskvncviewer.desktop"
  export DISPLAY=:92 WEBKIT_DISABLE_DMABUF_RENDERER=1
  Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp >"$output/xvfb.log" 2>&1 &
  display_pid=$!
  start_app() {
    dbus-run-session -- "$app" >>"$output/app.log" 2>&1 &
    app_pid=$!
  }
  stop_app() { pkill -TERM -x deskvncviewer; }
  app_running() { pgrep -x deskvncviewer >/dev/null; }
fi

wait_for() {
  local attempts=$1 description=$2
  shift 2
  for ((attempt=0; attempt<attempts; attempt++)); do
    if "$@"; then return 0; fi
    sleep 1
  done
  printf 'FAIL: %s\n' "$description" >&2
  return 1
}
plane_ready() { [[ -x "$dvv" ]] && "$dvv" doctor 2>/dev/null | grep -q '^ *present'; }
app_stopped() { ! app_running; }
fixture_ready() { grep -q 'listening on 127\.0\.0\.1:' "$output/fixture.log"; }

test "$installed_version" = "$version"
echo "PASS: $mode $installed_version deployment"
if [[ "$mode" != dmg ]]; then wait_for 30 'Xvfb did not start' xdpyinfo -display "$DISPLAY" >/dev/null; fi
test ! -e "$data/deskvnc.db"
start_app
wait_for 75 'installed app did not start normally' plane_ready
app_running
test -s "$data/deskvnc.db"
"$dvv" doctor
echo 'PASS: first launch and local API on an empty profile'
stop_app
wait_for 40 'app did not stop before the test profile was prepared' app_stopped

target/debug/examples/mock_vnc_server 0 > "$output/fixture.log" 2>&1 &
fixture_pid=$!
wait_for 30 'local VNC fixture did not listen' fixture_ready
port=$(sed -n 's/^mock VNC server listening on 127\.0\.0\.1:\([0-9]*\)$/\1/p' "$output/fixture.log")
python3 - "$data/deskvnc.db" "$port" <<'PY'
import sqlite3
import sys
import time

with sqlite3.connect(sys.argv[1]) as db:
    now = int(time.time())
    db.execute(
        """INSERT INTO hosts (id, friendly_name, address, port, protocol, created_at, updated_at)
           VALUES ('release-fixture', 'release-vnc', '127.0.0.1', ?, 'vnc', ?, ?)""",
        (int(sys.argv[2]), now, now),
    )
    db.executemany(
        """INSERT INTO settings (key, value) VALUES (?, ?)
           ON CONFLICT(key) DO UPDATE SET value=excluded.value""",
        [("agent_host_access", '{"127.0.0.1":"allowed"}'), ("registry_auto_register", "false")],
    )
PY

start_app
wait_for 75 'installed app did not restart' plane_ready
for session in 1 2; do
  "$dvv" open release-vnc --perceive --json | tee "$output/open-$session.json"
  limb=$(python3 -c 'import json, sys; print(json.load(sys.stdin)["limb"]["limb_id"])' \
    < "$output/open-$session.json")
  "$dvv" wait "$limb" --until connected --timeout 30000
  capture_frame() {
    "$dvv" screen "$limb" --scale 0.5 --out "$output/vnc-$session.png" >/dev/null 2>&1 &&
      "$image_python" - "$output/vnc-$session.png" <<'PY'
from PIL import Image
import sys

with Image.open(sys.argv[1]) as image:
    assert image.size == (320, 240), image.size
    rgb = image.convert("RGB")
    expected = {
        (80, 60): (220, 40, 40),
        (240, 60): (40, 180, 60),
        (80, 180): (50, 90, 220),
        (240, 180): (230, 200, 40),
    }
    for position, target in expected.items():
        received = rgb.getpixel(position)
        assert max(abs(a - b) for a, b in zip(received, target)) <= 5, (position, received, target)
print("320x240 frame: all four VNC fixture colors match")
PY
  }
  wait_for 25 'published app did not capture a matching VNC frame' capture_frame
  "$dvv" close "$limb"
  echo "PASS: VNC session $session connected, delivered the expected image and disconnected"
done
