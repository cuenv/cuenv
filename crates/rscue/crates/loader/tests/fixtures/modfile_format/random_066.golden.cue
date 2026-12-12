module: "x.example/deep/path@v2"
language: version: "v0.12.0"
source: kind:      "self"
deps: {
	"a.example@v2": v:       "v2.2.12"
	"b.example/x@v0": v:     "v0.0.2"
	"foo.example/bar@v2": v: "v2.1.11"
	"z.example/very/long/module/path@v2": {
		v:       "v2.0.5"
		default: true
	}
}
custom: "a.example": v: long_field_name: ["\u2028", {if: null}]
