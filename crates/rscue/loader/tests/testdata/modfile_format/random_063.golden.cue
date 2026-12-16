module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v1": v: "v1.0.3"
	"foo.example/bar@v1": {
		v:       "v1.0.0"
		default: true
	}
}
