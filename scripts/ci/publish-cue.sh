#!/usr/bin/env bash
# Publishes the CUE module through cuenv's own release backend, the same code
# path the `ci.cue-publish-rehearsal` task dry-runs on every pull request.
set -euo pipefail
exec cuenv release cue --version "${TAG:?TAG is not set}"
