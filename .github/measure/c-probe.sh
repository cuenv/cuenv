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
export CI=true RUST_LOG=cuenv_task_exec=debug,cuenv=info
for i in 1 2; do t "probe_$i" "$CUENV" task probe --skip-dependencies; done
grep -hE 'action cache|skipping cache|cache hit|cache miss' /tmp/measure/probe_*.log > /tmp/measure/probe-cache-lines.txt || true
git status --porcelain --ignored | head -40 > /tmp/measure/status-before-lint.txt
git checkout -- env.cue
python3 - <<'PY'
s = open('env.cue').read()
old = '\t\t\targs:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]\n\t\t\tinputs:    _baseInputs'
new = '\t\t\targs:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]\n\t\t\tcache: mode: "read-write"\n\t\t\tinputs:    list.Concat([_baseInputs, ["clippy.toml", ".cargo/config.toml"]])'
assert old in s
open('env.cue', 'w').write(s.replace(old, new))
PY
for i in 1 2; do t "lint_$i" "$CUENV" task lint --skip-dependencies; git status --porcelain --ignored | head -40 > /tmp/measure/status-after-lint-$i.txt; git diff --stat > /tmp/measure/diff-stat-after-lint-$i.txt; done
grep -hE 'action cache|skipping cache|cache hit|cache miss|inputs' /tmp/measure/lint_*.log | cut -c1-300 > /tmp/measure/lint-cache-lines.txt || true
find ~/.cache/cuenv/ac -type f > /tmp/measure/ac-files.txt
"$CUENV" cache stats > /tmp/measure/stats.txt 2>&1 || true
git checkout -- env.cue
