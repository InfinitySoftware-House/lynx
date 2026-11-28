#!/bin/sh
# Run on the server: takes `main` from GitHub and publishes the viewer page. The relay is not touched.
# Braces: the whole script is read before `git pull` can rewrite this file.
{
    set -eu
    cd "$(dirname "$0")/.."
    git pull --ff-only
    docker compose -f deploy/compose.yaml up -d --build --wait
    curl -fsS http://127.0.0.1:8095/ | cmp - static/index.html
    git log -1 --format='published %h %s'
    exit
}
