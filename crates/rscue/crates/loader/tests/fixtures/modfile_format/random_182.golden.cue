module: "example.com/m@v0"
language: version: "v0.12.0"
source: kind:      "self"
deps: {
	"a.example@v0": v: "v0.1.0"
	"a.example@v1": {
		v:       "v1.2.5"
		default: true
	}
	"a.example@v2": v:                       "v2.3.10"
	"b.example/x@v0": v:                     "v0.0.5"
	"b.example/x@v1": v:                     "v1.2.1"
	"z.example/very/long/module/path@v0": v: "v0.3.3"
}
custom: "a.example": {}
