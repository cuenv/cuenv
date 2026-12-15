These testscript files are copied unchanged from Go `cue` v0.18.0
(`cmd/cue/cmd/testdata/script`, Copyright The CUE Authors, Apache License 2.0).
`tests/go_scripts.rs` runs them against `rscue` to check parity for `mod get`,
`mod init`, `mod mirror`, `mod publish`, `mod resolve`, `mod tidy`, and
package loading through `eval`, `export`, and `vet`. The fixtures also cover
registry authentication, including token-server authentication with Docker
credentials. The publish scripts cover repository routing, authenticated
uploads, immutable tags, Git source selection and metadata, local replacements,
JSON output, and OCI image layout. The mirror scripts cover dependency traversal,
module-file version selection, registry routing, and dry-run digests with Go 1.27
compression. The runner tracks CLI integration gaps at each failing step.
