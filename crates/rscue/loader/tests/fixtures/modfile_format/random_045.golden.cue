module: "example.com/m@v0"
language: version: "v0.9.0"
source: kind:      "git"
custom: "other.example/tool": {
	a: [
		'b\x00y',
		[
			true,
			[
				false,
				"é",
				"""
					multi
					line

					""",
				'é',
				null,
				null,
				'b\x00y',
				true,
				"x",
				'b\x00y',
				"'single'",
				"\\(not interp)",
				"\u0001",
				true,
				"\u2028",
				15,
				"""
					multi
					line
					""",
				"tab\there",
				"q\"uote",
				"""
					multi
					line
					""",
				-2.5e-8,
				5,
				1.5,
				15,
				'b\x00y',
				42,
				"hello world",
				null,
				"hello world",
				"",
				null,
				0.000001,
				"""
					multi
					line
					""",
				"x",
				0,
				true,
				0,
				"\u0001",
				"q\"uote",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			],
		],
	]
	if: {
		$dollar: 42
		null:    "tab\there"
		x1: a: if: 0
	}
	true: """
		multi
		line

		"""
	v: ["back\\slash", [null, 1]]
	"with space": [
		{
			if:           'é'
			"with space": 'b\x00y'
			x1:           []
		}, {
			for: 'bytes'
			ü: {
				long_field_name: false
				true:            ""
			}
		},
		""
	]
}
