module: "example.com/m@v0"
language: version: "v0.9.0"
custom: {
	"other.example/tool": {
		"#def": [null]
		for:    'é'
		ü: {
			UPPER: [{"_hidden": 'é'}, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
			a:     [null, 'bytes', "'single'"]
			if:    -1
			long_field_name: 1
			"with space": v: {
				"#def":       -2.5e-8
				"with space": 'b\x00y'
			}
		}
	}
	"x.example": {
		if:              'é'
		long_field_name: -1
	}
}
