module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "git"
deps: "foo.example/bar@v0": v: "v0.2.5"
custom: "x.example": {
	x: "back\\slash"
	x1: if: [
		[false, "\u2028", 5], [
			"""
				multi
				line
				""",
			"""
				multi
				line
				""",
			null,
			0.000001,
			"é",
			"'single'",
			"\\(not interp)",
			"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			"\u0001",
			5,
			"\\(not interp)",
			null,
			"\u2028",
			true,
			5,
			false,
			42,
			true,
			1,
			"""
				multi
				line
				""",
			1000,
			null,
			"\\(not interp)",
			"""
				multi
				line

				""",
			0,
			15,
			1000,
			"'single'",
			1,
			"'single'",
			false,
			'bytes',
			"\\(not interp)",
			"",
			"é",
			'é',
			12345678901234567890,
			"\\(not interp)",
			false,
			null,
		],
		"""
			multi
			line
			""",
		[
			12345678901234567890,
			'bytes',
			"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			12345678901234567890,
			"hello world",
			null,
			"#{hash}",
			"""
				multi
				line

				""",
			'é',
			"back\\slash",
			'bytes',
			"é",
		],
		1,
	]
}
