module: "example.com/m@v0"
language: version: "v0.9.0"
source: kind: "git"
custom: {"other.example/tool": {"with space": [{if: 'é', "x1": [], "with space": 'b\x00y'}, {"ü": {long_field_name: false, "true": ""}, for: 'bytes'}, ""], a: ['b\x00y', [true, [false, "é", "multi\nline\n", 'é', null, null, 'b\x00y', true, "x", 'b\x00y', "'single'", "\\(not interp)", "\u0001", true, "\u2028", 0o17, "multi\nline", "tab\there", "q\"uote", "multi\nline", -2.5e-8, 0b101, 1.5, 0o17, 'b\x00y', 42, "hello world", null, "hello world", "", null, 0.000001, "multi\nline", "x", 0, true, 0, "\u0001", "q\"uote", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]]], true: "multi\nline\n", "if": {x1: {a: {if: 0}}, null: "tab\there", $dollar: 42}, v: ["back\\slash", [null, 1]]}}
