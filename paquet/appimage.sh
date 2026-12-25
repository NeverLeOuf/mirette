#!/bin/bash
# Fabrique dist/Mirette-x86_64.AppImage à partir de target/release/mirette.
# À lancer sur Ubuntu 24.04 : c'est la glibc de ce système qui fixe les distributions acceptées.
# usage : paquet/appimage.sh [version]
set -euo pipefail
cd "$(dirname "$0")/.."
sys=/usr/lib/x86_64-linux-gnu
app=target/AppDir
lib=$app/usr/lib
nom=Mirette-x86_64.AppImage
version=${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
# Là où Shelly, Gear Lever ou AppImageUpdate cherchent la version suivante.
maj="gh-releases-zsync|$(tr / '|' <<< "${GITHUB_REPOSITORY:-NeverLeOuf/mirette}")|latest|$nom.zsync"
runtime=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
empreinte=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

rm -rf "$app"
mkdir -p "$lib/gstreamer-1.0" "$app/usr/bin" "$app/usr/share/licenses" dist
cp target/release/mirette "$app/usr/bin/"
cp "$sys/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" "$lib/"
for g in coreelements app videoparsersbad videoconvertscale va openh264 vpx opus audioconvert audioresample; do
  cp "$sys/gstreamer-1.0/libgst$g.so" "$lib/gstreamer-1.0/"
done

# Restent celles du PC : les bibliothèques liées à ses pilotes ou à ses services (carte graphique,
# PipeWire, udev), et celles que ces pilotes chargent eux-mêmes dans une version peut-être plus récente.
du_pc='^(ld-linux.*|lib(c|m|dl|rt|pthread|resolv|gcc_s|stdc\+\+|z|zstd|lzma|elf|ffi|drm.*|gbm|EGL|GL.*|va|va-drm|pipewire-0\.3|udev|cap|systemd)\.so.*)$'
ldd "$app/usr/bin/mirette" "$lib/gst-plugin-scanner" "$lib"/gstreamer-1.0/*.so | awk '$2 == "=>" {print $1, $3}' | sort -u | while read -r nom chemin; do
  [[ $nom =~ $du_pc ]] && continue
  [ -e "$chemin" ] || { echo "bibliothèque introuvable : $nom" >&2; exit 1; }
  cp -L "$chemin" "$lib/$nom"
  p=$(dpkg-query -S "$(readlink -f "$chemin")" "$chemin" "/lib/${chemin#/usr/lib/}" 2>/dev/null | grep -v "^diversion\|^local diversion" | head -1 | cut -d: -f1 || true)
  [ -z "$p" ] || cp -L "/usr/share/doc/$p/copyright" "$app/usr/share/licenses/$p.txt"
done
cp assets/*LICENSE.txt "$app/usr/share/licenses/"

patchelf --set-rpath '$ORIGIN/../lib' "$app/usr/bin/mirette"
patchelf --set-rpath '$ORIGIN' "$lib"/*.so* "$lib/gst-plugin-scanner"
patchelf --set-rpath '$ORIGIN/..' "$lib"/gstreamer-1.0/*.so

install -m755 paquet/AppRun "$app/AppRun"
cp paquet/mirette.desktop assets/mirette.svg "$app/"
echo "X-AppImage-Version=$version" >> "$app/mirette.desktop"
ln -s mirette.svg "$app/.DirIcon"

curl -fsSL --retry 3 "$runtime" -o target/runtime
echo "$empreinte  target/runtime" | sha256sum -c --quiet
# Le lanceur réserve une section vide pour l'adresse des mises à jour.
read -r debut taille < <(readelf -SW target/runtime | sed -n 's/.* \.upd_info *[A-Z]* *[0-9a-f]* \([0-9a-f]*\) \([0-9a-f]*\) .*/\1 \2/p')
[ ${#maj} -lt $((16#$taille)) ]
printf %s "$maj" | dd of=target/runtime bs=1 seek=$((16#$debut)) conv=notrunc status=none

mksquashfs "$app" target/mirette.squashfs -root-owned -noappend -comp zstd -Xcompression-level 19 -quiet -no-progress
rm -f dist/*
cat target/runtime target/mirette.squashfs > "dist/$nom"
chmod +x "dist/$nom"
[ "$("dist/$nom" --appimage-updateinfo)" = "$maj" ]
(cd dist && zsyncmake -u "$nom" "$nom")
ls -lh dist
