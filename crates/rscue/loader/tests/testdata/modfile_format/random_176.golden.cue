module: "x.example/deep/path@v2"
language: version: "v0.9.0"
source: kind:      "self"
deps: "b.example/x@v1": v: "v1.3.12"
custom: "a.example": {
	name: """
		multi
		line
		"""
	x1: [
		{
			if: if: """
				multi
				line

				"""
			v: -7
		}, [
			{true: "é"}, [
				"\u0001",
				12345678901234567890,
				42,
				12345678901234567890,
				'b\x00y',
				null,
				16,
				true,
				'bytes',
				true,
				"""
					multi
					line

					""",
				"""
					multi
					line
					""",
				"'single'",
				"hello world",
				"hello world",
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				true,
				false,
				false,
				null,
				-7,
				15,
				'b\x00y',
				1e+2,
				false,
				false,
				"",
				42,
				"q\"uote",
				"tab\there",
				false,
				'é',
				5,
				"\\(not interp)",
				'é',
				null,
				"#{hash}",
				false,
				false,
				"\u0001",
			],
			"""
				multi
				line

				""",
		], [
			-1,
			[
				true,
				"\\(not interp)",
				0,
				false,
				'bytes',
				5,
				"'single'",
				1e+3,
				42,
				"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
				1e+2,
				16,
			],
			"q\"uote",
			null,
			'b\x00y',
		],
		"",
		{
			"_hidden": "\\(not interp)"
			ü:         ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 0.000001]
		}
	]
}
