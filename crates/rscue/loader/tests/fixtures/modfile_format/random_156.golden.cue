module: "example.com/m@v0"
language: version: "v0.12.0"
deps: {
	"b.example/x@v2": v:     "v2.3.3"
	"foo.example/bar@v0": v: "v0.0.12"
	"foo.example/bar@v2": {
		v:       "v2.1.12"
		default: true
	}
}
custom: {
	"a.example": {}
	"x.example": $dollar: 1
}
