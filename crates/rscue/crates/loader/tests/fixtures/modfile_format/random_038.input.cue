module: "x.example/deep/path@v2"
language: version: "v0.12.0"
deps: {"foo.example/bar@v1": {v: "v1.2.1", default: true}, "b.example/x@v2": {v: "v2.3.9"}}
custom: {"legacy": {"if": true, "null": {}, "needs-quote": "hello world", "b": "\\(not interp)", "": 'é'}}
