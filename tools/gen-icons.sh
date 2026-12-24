#!/bin/sh
# Regenerate the window and packaging icons with ImageMagick 7 and librsvg.
set -eu
cd "$(dirname "$0")/.."
render() {
    magick -background none -density 384 RSVG:- -resize 512x512 -strip "PNG32:$1"
}
render assets/icon.png < assets/icon.svg
sed -e 's/#21262e/#e7effc/g' -e 's/#d6e7ff/#264671/g' \
    -e 's/#69a5fa/#3279da/g' -e 's/#f1f6ff/#152e52/g' assets/icon.svg |
    render assets/icon-light.png
magick assets/icon.png -define icon:auto-resize=256,128,64,48,32,24,16 packaging/windows/feather-code.ico
