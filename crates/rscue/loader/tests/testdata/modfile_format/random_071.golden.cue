module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: {
	"a.example@v1": {
		v:       "v1.3.1"
		default: true
	}
	"a.example@v2": v:                       "v2.0.8"
	"b.example/x@v1": v:                     "v1.0.7"
	"b.example/x@v2": v:                     "v2.0.5"
	"z.example/very/long/module/path@v1": v: "v1.1.6"
}
