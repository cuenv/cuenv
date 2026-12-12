These testscript files are copied unchanged from Go `cue` v0.18.0
(`cmd/cue/cmd/testdata/script`, Copyright The CUE Authors, Apache License 2.0).
`tests/go_scripts.rs` runs them against `rscue` to check parity for `mod get`,
`mod init`, `mod resolve`, `mod tidy`, and package loading through `eval`,
`export`, and `vet`. The fixtures also cover registry authentication,
including token-server authentication with Docker credentials.
