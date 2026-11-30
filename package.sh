#!/bin/bash
# Builds "dist/Lynx Studio.app", a streamer that needs nothing else installed, and a zip of it.
# Run on the build Mac (needs Rust and ffmpeg, e.g. from Homebrew):
#   ./package.sh [path/to/ffmpeg]
# SIGN_IDENTITY="Developer ID Application: …" signs with your certificate instead of ad hoc.
set -euo pipefail
cd "$(dirname "$0")"

[ "$(uname -s)" = Darwin ] || { echo "package.sh runs on macOS; on Windows use package.ps1" >&2; exit 1; }
ffmpeg=${1:-$(command -v ffmpeg || true)}
[ -x "$ffmpeg" ] || { echo "ffmpeg not found: brew install ffmpeg" >&2; exit 1; }
# The list goes in a variable: grep -q closing the pipe early would fail the script under pipefail.
for need in "-encoders h264_videotoolbox" "-encoders libopus" "-devices avfoundation"; do
    list=$("$ffmpeg" -hide_banner "${need% *}" 2>/dev/null)
    grep -q "${need#* }" <<<"$list" || { echo "$ffmpeg has no ${need#* }" >&2; exit 1; }
done

cargo build --profile dist --bin lynx-stream

app="dist/Lynx Studio.app"
bin="$app/Contents/MacOS"
# ffmpeg stays out of MacOS: from there macOS takes it for the app itself and, when it captures
# the screen, gives it a second Dock icon that never stops bouncing.
helpers="$app/Contents/Helpers"
lib="$app/Contents/Frameworks"
rm -rf "$app"
mkdir -p "$bin" "$helpers" "$lib" "$app/Contents/Resources"
cp target/dist/lynx-stream "$bin/"
cp -L "$ffmpeg" "$helpers/ffmpeg"
chmod u+w "$helpers/ffmpeg"

# Copies into the app every library ffmpeg loads from outside the system, and those they load,
# and points each reference at the copy.
# usage: embed <file in the app> <where it came from> <prefix leading to Frameworks>
embed() {
    local file=$1 from=$2 prefix=$3 ref src name rpath
    # The first line of `otool -L` is the file itself; a library also lists its own name.
    for ref in $(otool -L "$file" | awk 'NR > 1 { print $1 }'); do
        case $ref in /usr/lib/* | /System/*) continue ;; esac
        name=${ref##*/}
        [ "$name" = "${file##*/}" ] && continue
        case $ref in
            @loader_path/*) src="$(dirname "$from")/${ref#@loader_path/}" ;;
            @rpath/*)
                src="$(dirname "$from")/${ref#@rpath/}"
                for rpath in $(otool -l "$from" | awk '/LC_RPATH/ { r = 1 } r && $1 == "path" { print $2; r = 0 }'); do
                    rpath=${rpath/@loader_path/$(dirname "$from")}
                    if [ -f "$rpath/${ref#@rpath/}" ]; then src="$rpath/${ref#@rpath/}"; break; fi
                done
                ;;
            *) src=$ref ;;
        esac
        [ -f "$src" ] || { echo "library not found: $ref, needed by $from" >&2; exit 1; }
        install_name_tool -change "$ref" "$prefix$name" "$file" 2>/dev/null
        if [ ! -f "$lib/$name" ]; then
            # The real file's folder is what its own relative references start from.
            src=$(realpath "$src")
            cp "$src" "$lib/$name"
            chmod u+w "$lib/$name"
            install_name_tool -id "@loader_path/$name" "$lib/$name" 2>/dev/null
            embed "$lib/$name" "$src" "@loader_path/"
        fi
    done
}
embed "$helpers/ffmpeg" "$(realpath "$ffmpeg")" "@executable_path/../Frameworks/"

# The oldest macOS every file in the app runs on: Homebrew builds for recent ones only.
minos=$(for f in "$bin"/* "$helpers"/* "$lib"/*; do otool -l "$f" | awk '$1 == "minos" { print $2 }'; done |
    sort -t. -k1,1n -k2,2n | tail -1)
version=$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)

icons=$(mktemp -d)/Lynx.iconset
mkdir "$icons"
for size in 16 32 128 256 512; do
    sips -s format png -z $size $size macos/icon.svg --out "$icons/icon_${size}x$size.png" >/dev/null
    sips -s format png -z $((size * 2)) $((size * 2)) macos/icon.svg --out "$icons/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/Lynx.icns"
rm -rf "$(dirname "$icons")"

sed -e "s/@VERSION@/$version/" -e "s/@MINOS@/$minos/" macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"

# Changing a file's references voids its signature: everything is signed again, inside out.
identity=${SIGN_IDENTITY:--}
codesign --force --sign "$identity" "$lib"/*.dylib "$helpers/ffmpeg"
codesign --force --sign "$identity" "$app"
codesign --verify --deep --strict "$app"

# Fails here, not on the streamer's Mac, if a library is missing from the app.
env -i "$helpers/ffmpeg" -hide_banner -version >/dev/null
if otool -L "$bin"/* "$helpers"/* "$lib"/* | grep -E '^\s+(/opt|/usr/local|@rpath)' >&2; then
    echo "the app still loads libraries from outside itself" >&2
    exit 1
fi

rm -f "dist/Lynx-Studio-macOS.zip"
ditto -c -k --keepParent "$app" "dist/Lynx-Studio-macOS.zip"
echo "ready: $PWD/$app (macOS $minos or later, $(uname -m))"
