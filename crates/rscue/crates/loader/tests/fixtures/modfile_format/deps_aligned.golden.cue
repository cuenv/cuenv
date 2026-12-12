module: "example.com/main"
language: version: "v0.18.0"
source: kind:      "self"
deps: {
	"a.example@v0": v: "v0.0.1"
	"b.example@v2": v: "v2.0.0"
	"foo.example/bar@v0": {
		v:       "v0.1.0"
		default: true
	}
	"z.example/longer/path@v1": v: "v1.2.3"
}
