#!/usr/bin/env bash
# B with the cuenv task cache: local action cache, then a bazel-remote REAPI
# server standing in for the shared cache, to see what a fresh runner gets.
cd "$GITHUB_WORKSPACE"; source .github/measure/lib.sh
echo "| step | time | rc |" >> "$GITHUB_STEP_SUMMARY"; echo "|---|---|---|" >> "$GITHUB_STEP_SUMMARY"
t build_cuenv nix build .#cuenv --accept-flake-config -o /tmp/cuenv-bin
CUENV=/tmp/cuenv-bin/bin/cuenv
# Cache the cargo tasks (the repo caches none today).
python3 - <<'PY'
import re
s = open('env.cue').read()
s = s.replace('''	args:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]
			cache: mode: "read-write"
			inputs:    list.Concat([_baseInputs, ["clippy.toml", ".cargo/config.toml"]])''', '''	args:      ["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"]
			cache: mode: "read-write"
			inputs:    list.Concat([_baseInputs, ["clippy.toml", ".cargo/config.toml"]])''')
open('env.cue','w').write(s)
PY
git diff --stat env.cue | tee /tmp/measure/env-patch.txt
export CI=true
t C_task_list "$CUENV" task
t C_lint_miss "$CUENV" task lint --skip-dependencies
t C_lint_hit "$CUENV" task lint --skip-dependencies
touch_core
t C_lint_edit_miss "$CUENV" task lint --skip-dependencies
cp -r ~/.cache/cuenv /tmp/measure/cuenv-cache-listing 2>/dev/null || true
"$CUENV" cache stats > /tmp/measure/cache-stats-local.txt 2>&1 || true
# Remote: does a task publish, and does a fresh runner get a hit?
nix shell --inputs-from . nixpkgs#bazel-remote -c bash -c '
  bazel-remote --dir /tmp/brc --max_size 10 --port 18080 --grpc_port 19092 > /tmp/measure/bazel-remote.log 2>&1 &
  echo $! > /tmp/brpid'
sleep 5
export CUENV_REMOTE_CACHE=grpc://127.0.0.1:19092 CUENV_REMOTE_CACHE_UPLOAD=true
rm -rf ~/.cache/cuenv .cuenv
t R_lint_miss_upload "$CUENV" task lint --skip-dependencies
find /tmp/brc -type f | wc -l | tee /tmp/measure/remote-files.txt; du -sh /tmp/brc | tee /tmp/measure/remote-size-after-upload.txt
rm -rf ~/.cache/cuenv .cuenv
"$CUENV" cache stats > /tmp/measure/cache-stats-after-upload.txt 2>&1 || true
t R_lint_fresh_runner "$CUENV" task lint --skip-dependencies
"$CUENV" task lint --skip-dependencies -o json > /tmp/measure/lint-fresh-json.txt 2>&1 || true
kill "$(cat /tmp/brpid)" 2>/dev/null || true
git checkout -- env.cue crates/core/src/lib.rs
