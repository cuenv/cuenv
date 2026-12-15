module: "example.com/m@v0"
language: version: "v0.12.0"
source: kind: "self"
deps: {"b.example/x@v1": {v: "v1.2.1"}, "a.example@v0": {v: "v0.1.0"}, "b.example/x@v0": {v: "v0.0.5"}, "z.example/very/long/module/path@v0": {v: "v0.3.3"}, "a.example@v2": {v: "v2.3.10"}, "a.example@v1": {v: "v1.2.5", default: true}}
custom: {"a.example": {}}
