module: "example.com/m@v0"
language: version: "v0.18.0"
source: kind:      "git"
deps: {
	"a.example@v0": v:       "v0.3.12"
	"foo.example/bar@v0": v: "v0.3.2"
	"foo.example/bar@v2": {
		v:       "v2.3.3"
		default: true
	}
	"z.example/very/long/module/path@v2": v: "v2.1.3"
}
custom: "a.example": {
	"#def": 0
	"_hidden": {
		$dollar: false
		a:       16
		b: $dollar: 'bytes'
		name: [
			[
				'b\x00y',
				"",
				null,
				"#{hash}",
				'é',
				"\u0001",
				"'single'",
				'bytes',
				"é",
				"tab\there",
				-7,
				"x",
				false,
				"é",
				"tab\there",
				false,
				true,
				"back\\slash",
				1,
				"#{hash}",
				"hello world",
				null,
				'é',
				42,
				'bytes',
				"""
					multi
					line
					""",
				false,
				true,
				null,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				0.000001,
				null,
				true,
				'b\x00y',
				-2.5e-8,
				-7,
				"\u2028",
				"'single'",
				16,
				"",
			],
			'é',
		]
		x: [[
			0,
			-1,
			false,
			-7,
			false,
			0,
			"x",
			0,
			16,
			"é",
			12345678901234567890,
			'é',
			null,
			"back\\slash",
			false,
			"tab\there",
			"hello world",
			true,
			'b\x00y',
			-2.5e-8,
			'bytes',
			'bytes',
			"""
				multi
				line

				""",
			"""
				multi
				line
				""",
			"\u2028",
			-7,
			42,
			1000,
			1000,
			12345678901234567890,
			'bytes',
			'é',
			"\u2028",
			-2.5e-8,
			12345678901234567890,
			true,
			null,
			true,
			0,
			"\u0001",
		]]
	}
	for:             "x"
	if:              'b\x00y'
	long_field_name: {}
}
