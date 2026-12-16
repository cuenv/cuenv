module: "example.com/m"
language: version: "v0.12.0"
source: kind: "self"
deps: {"a.example@v1": {v: "v1.2.11", default: true}}
custom: {"other.example/tool": {"_hidden": {true: [{UPPER: 'bytes'}], v: ["hello world", {true: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}, [-7, -7, 0.000001, "é", 'é'], 0o17, 'b\x00y', "back\\slash", {long_field_name: null, "with space": 0}, "multi\nline", false, -7, null, {for: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "a": 0.000001}], b: 12345678901234567890}, "a": {"x": "tab\there", UPPER: "'single'"}, "needs-quote": [[0.000001, ['b\x00y', 'é', "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "multi\nline", -7], 'é', false, "", ["tab\there"], [-7, 'é', false, null, 0], null, [], "\u2028", false, {x1: -7, null: 'b\x00y', "for": 'é', "": "q\"uote", "x": 12345678901234567890}]], "x1": "q\"uote", "UPPER": "multi\nline\n"}}
