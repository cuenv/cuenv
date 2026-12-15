module: "example.com/m"
language: version: "v0.9.0"
deps: {
	"a.example@v2": {
		v:       "v2.1.12"
		default: true
	}
	"z.example/very/long/module/path@v1": {
		v:       "v1.2.3"
		default: true
	}
}
custom: {
	legacy: "with space": false
	"x.example": {
		"#def": {
			"_hidden": 'bytes'
			for:       "tab\there"
			true:      -1
		}
		if: if: [
			'b\x00y',
			[false, 0, 'bytes', null, 'bytes', "q\"uote", null, 1e+2, "hello world", 'b\x00y', null, 'b\x00y'],
		]
		v: "back\\slash"
	}
}
