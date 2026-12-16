module: "x.example/deep/path@v2"
language: version: "v0.9.0"
source: kind: "self"
deps: {"b.example/x@v1": {v: "v1.3.12"}}
custom: {"a.example": {"x1": [{"if": {if: "multi\nline\n"}, v: -7}, [{"true": "é"}, ["\u0001", 12345678901234567890, 42, 12345678901234567890, 'b\x00y', null, 0x10, true, 'bytes', true, "multi\nline\n", "multi\nline", "'single'", "hello world", "hello world", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", true, false, false, null, -7, 0o17, 'b\x00y', 100.0, false, false, "", 42, "q\"uote", "tab\there", false, 'é', 0b101, "\\(not interp)", 'é', null, "#{hash}", false, false, "\u0001"], "multi\nline\n"], [-1, [true, "\\(not interp)", 0, false, 'bytes', 0b101, "'single'", 1e3, 42, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 1.0e2, 0x10], "q\"uote", null, 'b\x00y'], "", {"ü": ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 0.000001], "_hidden": "\\(not interp)"}], name: "multi\nline"}}
