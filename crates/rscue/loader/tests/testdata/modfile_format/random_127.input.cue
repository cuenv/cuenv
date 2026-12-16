module: "x.example/deep/path@v2"
language: version: "v0.9.0"
source: kind: "self"
deps: {"z.example/very/long/module/path@v1": {v: "v1.2.9", default: true}}
custom: {"a.example": {if: [[{"a": false, "_hidden": 'é', "": "é", UPPER: "back\\slash", "ü": "multi\nline\n"}, {"null": false}], "multi\nline\n", "multi\nline"]}}
