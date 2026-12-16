module: "x.example/deep/path@v2"
language: version: "v0.18.0"
deps: {
	"a.example@v2": v:                       "v2.1.2"
	"b.example/x@v2": v:                     "v2.1.5"
	"foo.example/bar@v0": v:                 "v0.2.11"
	"foo.example/bar@v1": v:                 "v1.2.4"
	"foo.example/bar@v2": v:                 "v2.0.11"
	"z.example/very/long/module/path@v2": v: "v2.1.2"
}
custom: {
	"a.example": x: "hello world"
	"x.example": {}
}
