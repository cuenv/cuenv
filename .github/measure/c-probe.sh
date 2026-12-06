#!/usr/bin/env bash
# Why does an identical rerun of a cached cargo task not hit? Run a cheap task
# with the lint task's inputs three times and diff the recorded actions.
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
t build_cuenv nix build .#cuenv --accept-flake-config -o /tmp/cuenv-bin
CUENV=/tmp/cuenv-bin/bin/cuenv
python3 - <<'PY'
s = open('env.cue').read()
marker = "\t\t// --- Linting ---\n"
probe = '''\t\t// --- Linting ---
\t\tprobe: #cargo & {
\t\t\targs:   ["--version"]
\t\t\tcache: mode: "read-write"
\t\t\tinputs: list.Concat([_baseInputs, ["clippy.toml", ".cargo/config.toml"]])
\t\t}
'''
assert marker in s
open('env.cue','w').write(s.replace(marker, probe, 1))
PY
export CI=true
for i in 1 2 3; do t "probe_$i" "$CUENV" task probe --skip-dependencies; done
"$CUENV" cache stats > /tmp/measure/stats.txt 2>&1 || true
ls -R ~/.cache/cuenv/ac 2>/dev/null | head -20 > /tmp/measure/ac-listing.txt
mapfile -t ACS < <(find ~/.cache/cuenv/ac -type f | sed 's#.*/sha256/##; s#/##' | sort)
printf '%s\n' "${ACS[@]}" > /tmp/measure/ac-digests.txt
if [ "${#ACS[@]}" -ge 2 ]; then
  "$CUENV" cache diff "${ACS[0]}" "${ACS[1]}" > /tmp/measure/diff-01.txt 2>&1 || true
  "$CUENV" cache diff "${ACS[0]}" "${ACS[1]}" -o json > /tmp/measure/diff-01.json 2>&1 || true
  "$CUENV" cache inspect "${ACS[0]}" -o json > /tmp/measure/inspect-0.json 2>&1 || true
fi
git checkout -- env.cue
