#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
if [[ $(id -u) == 0 ]]; then
    echo 'Run this as a regular user with Docker access.' >&2
    exit 1
fi
export PORYGON_UID="$(id -u)" PORYGON_GID="$(id -g)"
export PORYGON_TOKEN_PATH=./discord.token
umask 077
docker compose version >/dev/null
mkdir -p media .porygon-z
case "${1:-start}" in
    check) docker compose build; exit 0 ;;
    logs) docker compose logs -f --tail=60; exit 0 ;;
    stop) docker compose down; exit 0 ;;
    update) docker compose build --pull --no-cache ;;
    start|token) ;;
    *) echo 'Use bash vm.sh [start|check|logs|token|update|stop]' >&2; exit 2 ;;
esac
if [[ ! -s discord.token || "${1:-}" == token ]]; then
    docker compose build
    read -rs -p 'Discord bot token (hidden input): ' token
    printf '\n'
    [[ -n "$token" && ! "$token" =~ [[:space:]] ]] || exit 1
    candidate="$(mktemp ./.discord.XXXXXXXX.token)"
    trap 'rm -f -- "$candidate"' EXIT
    printf '%s' "$token" > "$candidate"
    unset token
    PORYGON_TOKEN_PATH="$candidate" docker compose run --rm --no-deps -T porygon-z --verify-app
    mv -f -- "$candidate" discord.token
    trap - EXIT
fi
chmod 600 discord.token
docker compose up -d --build --force-recreate
