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
# lint with the real definition from env.cue (cache enabled below), run twice
python3 - <<'PY'
s = open('env.cue').read()
old = '\t\t\targs:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]\n'
assert old in s
open('env.cue', 'w').write(s.replace(old, old + '\t\t\tcache: mode: "read-write"\n', 1))
PY
for i in 1 2; do t "lint_$i" "$CUENV" task lint --skip-dependencies; cp -r ~/.cache/cuenv /tmp/measure/cache-after-$i; done
# The dev shell as cuenv's Nix runtime activates it, twice.
nix print-dev-env . --json > /tmp/measure/devenv-1.json 2>/dev/null || true
nix print-dev-env . --json > /tmp/measure/devenv-2.json 2>/dev/null || true
diff <(jq -S . /tmp/measure/devenv-1.json) <(jq -S . /tmp/measure/devenv-2.json) > /tmp/measure/devenv.diff || true
find ~/.cache/cuenv -type f -path '*cas*' | while read -r f; do echo "== $f"; strings -n 3 "$f" | head -80; done > /tmp/measure/cas-strings.txt
git checkout -- env.cue
