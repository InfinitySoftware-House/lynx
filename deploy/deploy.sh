#!/bin/sh
# Run on the server: takes `main` from GitHub and publishes it.
#   deploy.sh         viewer page; the relay is not touched
#   deploy.sh relay   relay: a new build restarts it, interrupting live streams for a moment
# Braces: the whole script is read before `git pull` can rewrite this file.
{
    set -eu
    cd "$(dirname "$0")/.."
    what=${1:-web}
    case $what in web | relay) ;; *) echo "usage: deploy.sh [web|relay]" >&2; exit 2 ;; esac
    git pull --ff-only
    if [ "$what" = web ]; then
        docker compose -f deploy/compose.yaml up -d --build --wait
        test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8095/watch)" = 401 # private: asks for the password
        curl -fsS http://127.0.0.1:8095/ | grep -q '<title>'
        curl -s -o /dev/null -D - 'http://127.0.0.1:8095/?room=x' | grep -qi '^location: /watch?room=x' # old links keep working
        curl -fsS 'http://127.0.0.1:8095/?lang=en' | grep -q '<html lang="en"'
    else
        old=$(docker container inspect -f '{{.Image}}' lynx 2>/dev/null || true)
        docker compose -f deploy/relay.yaml build # the running relay keeps serving meanwhile
        # Keeps the replaced image to go back to; an unchanged build leaves that one alone.
        if [ -n "$old" ] && [ "$old" != "$(docker image inspect -f '{{.Id}}' lynx)" ]; then
            docker tag "$old" lynx:previous
        fi
        docker compose -f deploy/relay.yaml up -d
        curl -fsSk --retry 10 --retry-delay 1 --retry-connrefused https://127.0.0.1:4433/config
        echo
    fi
    git log -1 --format="published $what: %h %s"
    exit
}
