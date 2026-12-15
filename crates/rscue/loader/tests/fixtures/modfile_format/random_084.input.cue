module: "example.com/m"
language: version: "v0.12.0"
source: kind: "git"
deps: {"foo.example/bar@v0": {v: "v0.2.5"}}
custom: {"x.example": {"x": "back\\slash", x1: {if: [[false, "\u2028", 0b101], ["multi\nline", "multi\nline", null, 0.000001, "é", "'single'", "\\(not interp)", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "\u0001", 0b101, "\\(not interp)", null, "\u2028", true, 0b101, false, 42, true, 1, "multi\nline", 1_000, null, "\\(not interp)", "multi\nline\n", 0, 0o17, 1_000, "'single'", 1, "'single'", false, 'bytes', "\\(not interp)", "", "é", 'é', 12345678901234567890, "\\(not interp)", false, null], "multi\nline", [12345678901234567890, 'bytes', "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 12345678901234567890, "hello world", null, "#{hash}", "multi\nline\n", 'é', "back\\slash", 'bytes', "é"], 1]}}}
