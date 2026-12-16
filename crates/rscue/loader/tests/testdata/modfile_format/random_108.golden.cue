module: "example.com/m"
language: version: "v0.12.0"
deps: {
	"a.example@v1": v:   "v1.3.9"
	"b.example/x@v1": v: "v1.1.4"
	"z.example/very/long/module/path@v1": {
		v:       "v1.0.4"
		default: true
	}
}
