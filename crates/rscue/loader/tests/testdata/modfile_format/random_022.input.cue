module: "example.com/m"
language: version: "v0.18.0"
source: kind: "self"
custom: {"x.example": {$dollar: [false, ['bytes', null, ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 'b\x00y', false]]], "": {"needs-quote": {name: ["x", 'b\x00y', false, 12345678901234567890, 1.0e2]}, ü: null, $dollar: "", UPPER: "\\(not interp)", true: null}}}
