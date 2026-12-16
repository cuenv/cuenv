module: "x.example/deep/path@v2"
language: version: "v0.9.0"
deps: {
	"a.example@v1": {
		v:       "v1.3.6"
		default: true
	}
	"foo.example/bar@v0": v: "v0.1.7"
	"foo.example/bar@v2": {
		v:       "v2.3.9"
		default: true
	}
	"z.example/very/long/module/path@v0": v: "v0.2.3"
	"z.example/very/long/module/path@v1": v: "v1.3.12"
}
custom: {
	legacy: {}
	"x.example": {
		$dollar: 1
		UPPER:   [[]]
		for:     {}
	}
}
