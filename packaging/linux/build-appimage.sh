#!/usr/bin/env bash
# Construit OSTranslator-<version>-x86_64.AppImage avec Tesseract et ses langues intégrés.
#
# Prérequis : binaire release compilé (cargo build --release), tesseract-ocr installé
# (sa copie et ses bibliothèques sont embarquées), curl.
# Usage : packaging/linux/build-appimage.sh [version] [langues tessdata_fast en plus...]
set -euo pipefail

cd "$(dirname "$0")/../.."
VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
shift || true
EXTRA_LANGS=("$@")

OUT="dist"
APPDIR="$(mktemp -d)/AppDir"
TOOLS="${TOOLS_DIR:-$HOME/.cache/ostranslator-appimage}"
mkdir -p "$OUT" "$TOOLS" "$APPDIR/usr/share/ostranslator/tessdata"

LINUXDEPLOY="$TOOLS/linuxdeploy-x86_64.AppImage"
if [ ! -x "$LINUXDEPLOY" ]; then
  curl -fsSL -o "$LINUXDEPLOY" \
    https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
  chmod +x "$LINUXDEPLOY"
fi

# Langues : celles du système (eng, osd...) + celles demandées, téléchargées depuis tessdata_fast.
TESSDATA_SYS="$(dirname "$(find /usr/share -path '*tessdata/eng.traineddata' -print -quit)")"
# configs/ est indispensable : la sortie `tsv` lue par OSTranslator y est définie.
cp -r "$TESSDATA_SYS"/*.traineddata "$TESSDATA_SYS"/configs "$APPDIR/usr/share/ostranslator/tessdata/"
for lang in "${EXTRA_LANGS[@]}"; do
  dest="$APPDIR/usr/share/ostranslator/tessdata/$lang.traineddata"
  [ -f "$dest" ] && continue
  curl -fsSL -o "$dest" "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/main/$lang.traineddata"
done

export APPIMAGE_EXTRACT_AND_RUN=1 # pas besoin de FUSE (CI, conteneurs)
export LINUXDEPLOY_OUTPUT_VERSION="$VERSION"
export OUTPUT="$OUT/OSTranslator-$VERSION-x86_64.AppImage"
"$LINUXDEPLOY" --appdir "$APPDIR" \
  --executable target/release/ostranslator \
  --executable "$(command -v tesseract)" \
  --desktop-file packaging/linux/ostranslator.desktop \
  --icon-file assets/ostranslator.png \
  --output appimage

echo "$OUTPUT"
