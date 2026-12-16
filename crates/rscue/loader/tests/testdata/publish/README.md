# CUE v0.18.0 publish fixtures

`module.cue` and `main.cue` are the inputs. Go `cue mod publish --out … --json v0.1.0`
with `CUE_REGISTRY=registry.example` produced `publish.json`, `oci-layout`,
`index.json`, and the OCI blobs. `module.zip` is the unmodified ZIP layer.

The Go generator in the parent scratch directory, `vgold/main.go`, reads that
same ZIP and calls `modregistry.Client.PutModule` and `PutModuleWithMetadata`
from `cuelang.org/go@v0.18.0`. It captures the ordinary and Git-annotated
manifests and error messages. The ordinary manifest was also compared byte for
byte with the CLI's manifest blob. The JSON manifests have no trailing newline.

The generator uses Go's `archive/zip` to produce `repacked.zip` (the same
files stored without compression), `changed.zip` (a different `main.cue`),
and `duplicate.zip` (a second entry for `main.cue`). It also records the
file list of a ZIP with repeated directory entries. Its OCI HTTP client
talks to an immutable Go registry through an in-process HTTP transport.
The Go registry retained the original manifest for the repacked archive.

Run the generator from `vgold` with the populated Go module cache.

```sh
GOCACHE=/private/tmp/claude-501/s/692791957558/scratchpad/s6/gocache-v \
    GOFLAGS=-mod=mod GOPROXY=off go run .
```
