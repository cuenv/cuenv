# Shared timing helper. `t <label> <command...>` appends "label seconds rc" to
# the results file and the job summary.
mkdir -p /tmp/measure
RESULTS=/tmp/measure/results.tsv
[ -f "$RESULTS" ] || : > "$RESULTS"
t() {
  local label=$1; shift
  local s e rc
  s=$(date +%s.%N)
  "$@" > "/tmp/measure/$label.log" 2>&1
  rc=$?
  e=$(date +%s.%N)
  dur=$(awk -v s="$s" -v e="$e" 'BEGIN{printf "%.1f", e-s}')
  printf '%s\t%s\t%s\n' "$label" "$dur" "$rc" | tee -a "$RESULTS"
  echo "| $label | $dur s | rc=$rc |" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
}
touch_core() { echo "// measure $(date +%s%N)" >> crates/core/src/lib.rs; }
CHECKS="cuenv-fmt cuenv-clippy cuenv-nextest cuenv"
build_check() { nix build ".#checks.x86_64-linux.$1" -L --accept-flake-config --no-link; }
build_pkg() { nix build .#cuenv -L --accept-flake-config --no-link; }
