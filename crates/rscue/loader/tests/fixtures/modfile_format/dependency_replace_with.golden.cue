module: "test.example/root"
language: version: "v0.18.0"
deps: {
	"dep.example/c@v0": {
		v:           "v0.1.0"
		default:     true
		replaceWith: "./c"
	}
	"t.example/d@v0": v: "v0.2.0"
}
