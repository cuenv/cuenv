module: "example.com/m@v0"
language: version: "v0.18.0"
source: kind: "git"
deps: {"foo.example/bar@v0": {v: "v0.0.11"}}
custom: {"legacy": {x: false, true: {b: [0, true, []], "$dollar": ["q\"uote"], "UPPER": {"x1": {x1: 'b\x00y', a: null, "x": "multi\nline", "#def": "#{hash}", if: "tab\there"}}, "true": {}, "#def": {"ü": 1, name: {true: -7}}}, $dollar: 0o17}, "a.example": {}}
