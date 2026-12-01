#!/bin/sh
# Writes the finished landing page: render.sh <output-dir> [name] [studio-name]
# The product name lives only here: change NAME (or pass it) to rename the page.
set -eu
out=${1:?usage: render.sh <output-dir> [name] [studio-name]}
name=${2:-Lynx}
studio=${3:-$name Studio}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
cp -R "$here/img" "$out/"
sed -e "s/{{STUDIO}}/$studio/g" -e "s/{{NAME}}/$name/g" "$here/index.html" > "$out/index.html"
