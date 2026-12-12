module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v1": v: "v1.3.5"
	"a.example@v2": {
		v:       "v2.2.4"
		default: true
	}
	"b.example/x@v1": v: "v1.3.7"
}
