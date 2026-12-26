#!/bin/bash
# Lance l'AppImage dans un système vierge, sans GStreamer : rien ne doit manquer dans le paquet.
# usage : paquet/essai.sh [image Docker, Fedora par défaut]
set -euo pipefail
cd "$(dirname "$0")/.."
docker run --rm -i --network host -e http_proxy -e https_proxy ${ESSAI_DOCKER:-} \
  -v "$PWD/dist:/dist:ro" -v /usr/bin/gst-inspect-1.0:/gst-inspect:ro "${1:-fedora:latest}" bash -s <<'FIN'
set -eu
if command -v dnf; then dnf -yq install pipewire-libs mesa-dri-drivers libva curl
elif command -v pacman; then pacman -Sy --noconfirm --needed libpipewire mesa libva curl
else apt-get update -qq; apt-get install -y -qq --no-install-recommends libpipewire-0.3-0t64 libgl1-mesa-dri libva2 libva-drm2 curl; fi >/dev/null 2>&1
cd /tmp
/dist/Mirette-x86_64.AppImage --appimage-extract >/dev/null
lib=/tmp/squashfs-root/usr/lib
if ldd $lib/*.so* $lib/gstreamer-1.0/*.so squashfs-root/usr/bin/mirette 2>&1 | grep "not found"; then exit 1; fi
for e in appsrc appsink queue capsfilter identity h264parse vp9parse openh264dec vp8dec vp9dec videoconvertscale opusdec audioconvert audioresample; do
  LD_LIBRARY_PATH=$lib GST_PLUGIN_SYSTEM_PATH_1_0=$lib/gstreamer-1.0 GST_PLUGIN_SCANNER_1_0=$lib/gst-plugin-scanner /gst-inspect --exists $e || { echo "élément absent : $e"; exit 1; }
done
LD_LIBRARY_PATH=$lib GST_PLUGIN_SYSTEM_PATH_1_0=$lib/gstreamer-1.0 GST_PLUGIN_SCANNER_1_0=$lib/gst-plugin-scanner /gst-inspect va | grep -q libgstva.so || { echo "greffon va refusé"; exit 1; }
export HOME=/tmp/maison MIRETTE_SOCKET=/tmp/mirette.sock APPIMAGE=/dist/Mirette-x86_64.AppImage APPDIR=/tmp/squashfs-root
mkdir -p "$HOME"
squashfs-root/AppRun --fond > journal 2>&1 &
for _ in $(seq 40); do curl -sk --noproxy '*' https://127.0.0.1:7443/ | grep -q '<title>' && ok=1 && break; sleep 0.25; done
[ "${ok:-}" ] || { echo "la page ne répond pas"; cat journal; exit 1; }
grep -qx 'TryExec=/dist/Mirette-x86_64.AppImage' "$HOME/.local/share/applications/mirette.desktop"
squashfs-root/AppRun quit
. /etc/os-release; echo "Mirette démarre sur $PRETTY_NAME."
FIN
