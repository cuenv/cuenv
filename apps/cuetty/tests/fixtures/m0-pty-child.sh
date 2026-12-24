#!/bin/sh
# Deterministic child for Cuetty's real-PTY tests. Invoke with /bin/sh.
# This script is only intended to run inside a disposable test PTY.
set -eu
LC_ALL=C
export LC_ALL

case "${1:-}" in
    exit)
        printf 'M0-READY\r\nM0-FINAL-OUTPUT\r\n'
        exit 23
        ;;
    full-exit)
        line=1
        while test "$line" -le 40; do
            printf 'M0-HISTORY-%02d\r\n' "$line"
            line=$((line + 1))
        done
        printf 'M0-FINAL-OUTPUT'
        exit 23
        ;;
    resize)
        stty -echo
        printf 'M0-READY\r\n'
        # Answers every `size` command, so a test can ask again until a resize that
        # reached the PTY after its first question shows.
        while IFS= read -r command; do
            test "$command" = size
            dimensions=$(stty size)
            printf 'M0-SIZE:%s\r\n' "$dimensions"
        done
        ;;
    shell-level)
        printf 'M0-SHLVL:%s\r\n' "${SHLVL:-missing}"
        ;;
    raw|bracketed|kitty|modify-other-keys|mouse-sgr|codex-sgr|alt-scroll|alt-scroll-app|alt-scroll-kitty)
        count=${2:?expected input byte count}
        case "$count" in
            ''|*[!0-9]*) exit 64 ;;
        esac
        stty raw -echo
        if test "$1" = bracketed; then
            printf '\033[?2004h'
        elif test "$1" = kitty; then
            printf '\033[>1u'
        elif test "$1" = modify-other-keys; then
            printf '\033[>4;2m'
        elif test "$1" = mouse-sgr; then
            printf '\033[?1000h\033[?1006h'
        elif test "$1" = codex-sgr; then
            printf '\033[?1049h\033[?1007l\033[?1000h\033[?1002h\033[?1003h\033[?1006h'
        elif test "$1" = alt-scroll; then
            printf '\033[?1049h\033[?1007h'
        elif test "$1" = alt-scroll-app; then
            printf '\033[?1049h\033[?1007h\033[?1h'
        elif test "$1" = alt-scroll-kitty; then
            printf '\033[?1049h\033[?1007h\033[?1h\033[>3u'
        fi
        printf 'M0-READY\r\n'
        bytes=$(dd bs=1 count="$count" 2>/dev/null | od -An -tx1 | tr -d ' \n')
        printf '\033[?2004l\033[<u\033[>4;0mM0-BYTES:%s\r\n' "$bytes"
        ;;
    hold)
        stty -echo
        printf 'M0-READY\r\n'
        IFS= read -r command
        printf 'M0-UNEXPECTED-INPUT:%s\r\n' "$command"
        ;;
    history)
        stty -echo
        line=1
        while test "$line" -le 40; do
            printf 'M0-HISTORY-%02d\r\n' "$line"
            line=$((line + 1))
        done
        printf 'M0-READY\r\n'
        IFS= read -r command
        printf 'M0-UNEXPECTED-INPUT:%s\r\n' "$command"
        ;;
    stale-cwd)
        stty -echo
        cd /tmp
        printf '\033]7;file:///tmp\007'
        cd /
        printf 'M0-READY\r\n'
        IFS= read -r command
        ;;
    *)
        printf 'usage: m0-pty-child.sh exit|full-exit|resize|shell-level|raw COUNT|bracketed COUNT|kitty COUNT|modify-other-keys COUNT|mouse-sgr COUNT|codex-sgr COUNT|alt-scroll COUNT|alt-scroll-app COUNT|alt-scroll-kitty COUNT|hold|history|stale-cwd\n' >&2
        exit 64
        ;;
esac
