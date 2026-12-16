module: "example.com/m@v0"
language: version: "v0.12.0"
source: kind:      "git"
deps: {
	"a.example@v2": v:       "v2.1.12"
	"b.example/x@v1": v:     "v1.1.12"
	"foo.example/bar@v2": v: "v2.2.9"
}
custom: "a.example": {}
