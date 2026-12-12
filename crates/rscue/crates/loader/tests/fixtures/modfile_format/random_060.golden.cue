module: "x.example/deep/path@v2"
language: version: "v0.12.0"
deps: {
	"b.example/x@v0": v: "v0.0.3"
	"b.example/x@v2": v: "v2.1.12"
	"foo.example/bar@v2": {
		v:       "v2.2.6"
		default: true
	}
}
custom: legacy: {
	"":        "tab\there"
	"_hidden": 42
	v: {
		"":        true
		"_hidden": [{"needs-quote": "back\\slash"}, "'single'"]
		if: true: {
			b:               'é'
			for:             true
			if:              false
			long_field_name: "é"
			null:            1e+2
		}
		true: [
			{UPPER: 'é'},
			"'single'",
			[], {},
			"\\(not interp)",
			{},
			'é',
			1,
			"hello world",
			{},
			null,
			"""
				multi
				line
				""",
			null,
			{
				ü: """
					multi
					line

					"""
			},
			"tab\there",
			{},
			"x",
			"x",
			'é',
			null,
			"\u0001",
			"x",
			[0, "\u0001"], [], [null, "", true, -1, 1e+2],
			"x",
			[42, 42, "x", true, "hello world"], [
				12345678901234567890,
				'é',
				true,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				1,
			],
			null,
			null,
			"back\\slash",
			"'single'",
			[1, 'bytes', 'é', null, "#{hash}"],
			"",
			[
				'é',
				false,
				true,
				false,
				"""
					multi
					line
					""",
				"é",
				null,
				false,
				"\u2028",
				-2.5e-8,
				false,
				"x",
				'é',
				-1,
				'bytes',
				1000,
				null,
				1e+2,
				'b\x00y',
				false,
				'bytes',
				null,
				'bytes',
				16,
				'b\x00y',
				"\\(not interp)",
				'é',
				-7,
				"\u2028",
				false,
				'b\x00y',
				false,
				"\u2028",
				true,
				"""
					multi
					line

					""",
				'b\x00y',
				"hello world",
				1.5,
				"\u2028",
				false,
			],
			"hello world",
			null,
			["\u2028"],
			'é',
			-7,
		]
		x1: 12345678901234567890
	}
	"with space": [{}, true]
	ü:            "'single'"
}
