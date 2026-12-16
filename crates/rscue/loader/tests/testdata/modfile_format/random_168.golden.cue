module: "example.com/m"
language: version: "v0.12.0"
deps: {
	"a.example@v1": {
		v:       "v1.2.7"
		default: true
	}
	"b.example/x@v0": {
		v:       "v0.2.9"
		default: true
	}
	"z.example/very/long/module/path@v1": {
		v:       "v1.0.3"
		default: true
	}
}
