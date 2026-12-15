module: "example.com/m"
language: version: "v0.12.0"
source: kind: "self"
custom: {"a.example": {"name": 12345678901234567890, $dollar: "multi\nline", "null": 'bytes', "with space": [{"_hidden": "x"}, "q\"uote", {UPPER: {"#def": "x"}, "with space": true, for: ["tab\there", 'é', true]}, 0, 'b\x00y'], "needs-quote": 'é'}}
