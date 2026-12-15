module: "example.com/m@v0"
language: version: "v0.9.0"
deps: "a.example@v1": v: "v1.2.4"
custom: {
	"a.example": {
		UPPER: [[
			{b: "'single'"}, [
				'é',
				true,
				"\\(not interp)",
				5,
				"\\(not interp)",
				"",
				1e+3,
				"\\(not interp)",
				false,
				"tab\there",
				"back\\slash",
				null,
			], ['bytes', null],
			"tab\there",
			[],
			"back\\slash",
			null,
			[null],
			"",
			'é',
			[true], {},
		]]
		null: ü: [-7, {}, 'é']
	}
	legacy: {
		"": "x"
		"_hidden": {
			"#def": null
			for:    [null, 'bytes']
			name: [
				'b\x00y',
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				{},
				"hello world",
				'bytes',
				[false],
				true,
				{
					long_field_name: 42
					"needs-quote":   "'single'"
					x1: """
						multi
						line
						"""
				},
				"\u2028",
				false,
				['bytes'], {
					"_hidden": true
					for:       true
					ü:         "\u2028"
				}
			]
		}
	}
}
