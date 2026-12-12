module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "self"
deps: "a.example@v1": {
	v:       "v1.2.11"
	default: true
}
custom: "other.example/tool": {
	UPPER: """
		multi
		line

		"""
	"_hidden": {
		b:    12345678901234567890
		true: [{UPPER: 'bytes'}]
		v: [
			"hello world",
			{true: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}, [
				-7,
				-7,
				0.000001,
				"é",
				'é',
			],
			15,
			'b\x00y',
			"back\\slash",
			{
				long_field_name: null
				"with space":    0
			},
			"""
				multi
				line
				""",
			false,
			-7,
			null,
			{
				a:   0.000001
				for: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
			}
		]
	}
	a: {
		UPPER: "'single'"
		x:     "tab\there"
	}
	"needs-quote": [[
		0.000001,
		[
			'b\x00y',
			'é',
			"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
			"""
				multi
				line
				""",
			-7,
		],
		'é',
		false,
		"",
		["tab\there"], [-7, 'é', false, null, 0],
		null,
		[],
		"\u2028",
		false,
		{
			"":   "q\"uote"
			for:  'é'
			null: 'b\x00y'
			x:    12345678901234567890
			x1:   -7
		}
	]]
	x1: "q\"uote"
}
