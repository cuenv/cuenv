module: "example.com/m@v0"
language: version: "v0.9.0"
deps: {
	"a.example@v2": v: "v2.1.5"
	"b.example/x@v1": {
		v:       "v1.3.6"
		default: true
	}
	"foo.example/bar@v0": v: "v0.3.10"
	"foo.example/bar@v1": v: "v1.1.8"
	"foo.example/bar@v2": v: "v2.0.10"
}
custom: "a.example": {}
