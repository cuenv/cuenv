module: "x.example/deep/path@v2"
language: version: "v0.18.0"
source: kind: "self"
deps: {"z.example/very/long/module/path@v2": {v: "v2.1.6"}, "z.example/very/long/module/path@v1": {v: "v1.0.4"}, "a.example@v1": {v: "v1.0.4"}}
custom: {"a.example": {"v": "multi\nline"}}
