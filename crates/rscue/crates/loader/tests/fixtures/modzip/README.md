# CUE module ZIP fixtures

The oracle was `cue v0.18.0` built with `go1.27.4 darwin/arm64`. The
standalone generator is in the sibling `zgold` directory, outside this
worktree. It calls `cuelang.org/go/mod/modzip` at `v0.18.0` for the module
archives and file reports, and calls `compress/flate.NewWriter(w, 5)` for the
raw streams. The Go toolchain and all modules came from the local caches.

From `zgold`, with the upstream CUE module's `go.sum` copied to a writable
local file, run:

```sh
GOCACHE=/private/tmp/claude-501/s/692791957558/scratchpad/s6/gocache-z \
GOFLAGS=-mod=mod GOPROXY=off go run . ../wt-z/crates/loader/tests/fixtures/modzip
```

The input files and metadata are defined in [the integration test](../../modzip.rs).
The large inputs are generated from the ASCII pattern `abcabc123XYZ\n` and
from xorshift32 with seed `0xc0ffee42` and shifts 13, 17, and 5. Each random
byte is the low byte of the updated state. The large archives and streams are
stored as SHA-256 digests. The many-file archive has 65,536 entries including
`cue.mod/module.cue`, so it exercises ZIP64 end records.

`published.zip` was extracted from the OCI image layout written by:

```sh
CUE_CACHE_DIR=../cache cue mod publish --out ../oci v0.1.0
```

This ran from a temporary module tree with `source: kind: "self"` and an empty
cache. The module source is in `create_from_dir_matches_the_zip_layer_published_by_cue`.
The command exited 0 with empty stderr. The ZIP layer digest in the manifest
was `sha256:3bbfafbe94295e7d86442790e446aa167da586573f39092732c98cdca32b0adb`.
