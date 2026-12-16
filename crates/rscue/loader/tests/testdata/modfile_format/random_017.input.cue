module: "example.com/m"
language: version: "v0.12.0"
source: kind: "git"
deps: {"foo.example/bar@v1": {v: "v1.0.6"}, "a.example@v1": {v: "v1.2.2"}, "a.example@v0": {v: "v0.3.12"}, "b.example/x@v2": {v: "v2.2.4", default: true}, "z.example/very/long/module/path@v2": {v: "v2.2.1"}}
custom: {"other.example/tool": {}}
