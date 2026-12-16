module: "x.example/deep/path@v2"
language: version: "v0.12.0"
source: kind: "git"
deps: {"a.example@v0": {v: "v0.2.1"}, "z.example/very/long/module/path@v1": {v: "v1.2.1", default: true}}
custom: {"legacy": {"": "q\"uote", "v": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "for": [0.000001, true, false, [{v: "hello world", UPPER: "x", "": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", $dollar: 1.0e2, ü: 1.0e2}, {name: 'é'}, null, ["tab\there"], [null, 0, 'é', "\u2028", 'bytes', null, "#{hash}", true, "multi\nline", true, "x", 1], "q\"uote", "\u0001", null, {"for": "'single'", null: 12345678901234567890, x1: false, if: 'bytes', ü: "#{hash}"}, null, {"a": -7, "": "hello world", "null": "x"}, {}], [], null, null, {}, true, {}, null, {true: ["é"]}], true: {"": true, "$dollar": {for: "\u0001", "name": {}}}, $dollar: true}, "a.example": {}}
