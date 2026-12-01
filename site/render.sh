#!/bin/sh
# Writes the finished pages: render.sh <output-dir> [name] [studio-name]
#   <output-dir>/index.html  Italian (default)    <output-dir>/en.html  English
# The product name lives only here: change NAME (or pass it) to rename the site.
# style.css, head.js and app.js are inlined into both pages.
set -eu
out=${1:?usage: render.sh <output-dir> [name] [studio-name]}
name=${2:-Lynx}
studio=${3:-$name Studio}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
for page in index en; do
    awk -v d="$here" '
        $0 == "@@STYLE@@"  { while ((getline l < (d "/style.css")) > 0) print l; next }
        $0 == "@@HEADJS@@" { while ((getline l < (d "/head.js")) > 0) print l; next }
        $0 == "@@SCRIPT@@" { while ((getline l < (d "/app.js")) > 0) print l; next }
        { print }' "$here/$page.html" |
        sed -e "s/{{STUDIO}}/$studio/g" -e "s/{{NAME}}/$name/g" > "$out/$page.html"
done
