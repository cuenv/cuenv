module: "example.com/m@v0"
language: version: "v0.18.0"
custom: "other.example/tool": ü: {
	"#def": 1e+2
	for: [
		true,
		{true: 'bytes'}, {
			"#def": 'b\x00y'
			name:   "tab\there"
		}, ['é', "\u2028", null], ['é', null, "'single'", null, null], {long_field_name: "x"}, ["hello world", 0.000001], {}, [
			null,
			false,
		], [
			"""
				multi
				line
				""",
			null,
			1.5,
			"\u2028",
			false,
		],
		1,
		[-1]
	]
	if: 'é'
}
