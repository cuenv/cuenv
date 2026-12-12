module: "x.example/deep/path@v2"
language: version: "v0.12.0"
source: kind:      "self"
deps: {
	"a.example@v1": {
		v:       "v1.0.5"
		default: true
	}
	"b.example/x@v2": v: "v2.2.0"
}
