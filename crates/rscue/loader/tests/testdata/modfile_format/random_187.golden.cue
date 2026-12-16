module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "git"
deps: {
	"a.example@v1": v: "v1.3.0"
	"b.example/x@v0": {
		v:       "v0.1.2"
		default: true
	}
	"b.example/x@v2": v: "v2.0.2"
}
