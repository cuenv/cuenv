module: "example.com/m@v0"
language: version: "v0.18.0"
deps: {
	"a.example@v0": {
		v:       "v0.3.11"
		default: true
	}
	"a.example@v2": v: "v2.0.1"
	"b.example/x@v1": {
		v:       "v1.2.3"
		default: true
	}
	"foo.example/bar@v0": v: "v0.2.8"
}
custom: legacy: true: "_hidden": {
	$dollar: 0.000001
	true:    true
	v: name: ""
}
