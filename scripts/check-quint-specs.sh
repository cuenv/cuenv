#!/usr/bin/env bash
# Keeps the Quint models in specs/quint tied to the code and to CI.
#
# CI checks each model, never the Rust it describes, so the ways a model goes
# quietly stale are the ones this script closes:
#   - a spec that no README row describes, or that the flake check never runs;
#   - an invariant the README promises that the flake check does not run;
#   - a source file a README row names that was renamed or deleted, so the
#     model describes code that is no longer there.
#
# Set QUINT_DRIFT_BASE to a git ref (for example origin/main) to also list the
# modelled files changed since that ref in a pull request that left their spec
# untouched. That list is advice for the reviewer, not a failure: most edits
# to modelled files do not change the protocol.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

readme="specs/quint/README.md"
flake="flake.nix"
fail=0

record_failure() {
	printf 'quint-specs-check: %s\n' "$1" >&2
	fail=1
}

for spec in specs/quint/*.qnt; do
	name="$(basename "$spec")"
	row="$(grep -F "| \`$name\` |" "$readme" || true)"
	if [[ -z "$row" ]]; then
		record_failure "$name has no row in $readme"
		continue
	fi

	# Columns: | spec | code it models | checked in CI |
	code_column="$(awk -F'|' '{ print $3 }' <<<"$row")"
	ci_column="$(awk -F'|' '{ print $4 }' <<<"$row")"

	while read -r path; do
		[[ -z "$path" ]] && continue
		if [[ ! -e "$path" ]]; then
			record_failure "$name models $path, which does not exist: update the model and $readme"
		fi
	done < <(grep -oE '`[A-Za-z0-9_./-]+/[A-Za-z0-9_./-]+`' <<<"$code_column" | tr -d '`' | sort -u)

	# The flake check runs `quint verify <spec> ... --invariants a b`; the
	# command spans two lines, so read both.
	command="$(grep -F -A1 "quint verify $name " "$flake" | tr '\n' ' ' || true)"
	if [[ -z "$command" ]]; then
		record_failure "$name is not run by the cuenv-quint-specs check in $flake"
		continue
	fi
	while read -r invariant; do
		[[ -z "$invariant" ]] && continue
		if ! grep -qE -- "--invariants.*[[:space:]]$invariant([[:space:]]|\$)" <<<"$command"; then
			record_failure "$readme says $name checks $invariant, but $flake does not run it"
		fi
	done < <(grep -oE '`[A-Za-z][A-Za-z0-9]*`' <<<"$ci_column" | tr -d '`' | sort -u)
done

if [[ -n "${QUINT_DRIFT_BASE:-}" ]] && git rev-parse --verify --quiet "$QUINT_DRIFT_BASE" >/dev/null; then
	changed="$(git diff --name-only "$QUINT_DRIFT_BASE"...HEAD)"
	for spec in specs/quint/*.qnt; do
		name="$(basename "$spec")"
		if grep -qxF "$spec" <<<"$changed"; then
			continue
		fi
		row="$(grep -F "| \`$name\` |" "$readme" || true)"
		while read -r path; do
			[[ -z "$path" ]] && continue
			if grep -qxF "$path" <<<"$changed"; then
				printf 'quint-specs-check: note: %s changed but %s did not; check the protocol it models\n' "$path" "$name" >&2
			fi
		done < <(awk -F'|' '{ print $3 }' <<<"$row" | grep -oE '`[A-Za-z0-9_./-]+/[A-Za-z0-9_./-]+`' | tr -d '`' | sort -u)
	done
fi

if [[ "$fail" -ne 0 ]]; then
	exit 1
fi

printf 'quint-specs-check: ok\n'
