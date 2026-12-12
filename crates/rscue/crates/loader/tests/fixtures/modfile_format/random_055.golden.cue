module: "x.example/deep/path@v2"
language: version: "v0.12.0"
source: kind:      "git"
deps: {
	"a.example@v0": v: "v0.2.1"
	"z.example/very/long/module/path@v1": {
		v:       "v1.2.1"
		default: true
	}
}
custom: {
	"a.example": {}
	legacy: {
		"":      "q\"uote"
		$dollar: true
		for: [
			0.000001,
			true,
			false,
			[
				{
					"":      "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
					$dollar: 1e+2
					UPPER:   "x"
					v:       "hello world"
					ü:       1e+2
				}, {name: 'é'},
				null,
				["tab\there"], [
					null,
					0,
					'é',
					"\u2028",
					'bytes',
					null,
					"#{hash}",
					true,
					"""
						multi
						line
						""",
					true,
					"x",
					1,
				],
				"q\"uote",
				"\u0001",
				null,
				{
					for:  "'single'"
					if:   'bytes'
					null: 12345678901234567890
					x1:   false
					ü:    "#{hash}"
				},
				null,
				{
					"":   "hello world"
					a:    -7
					null: "x"
				}, {}
			], [],
			null,
			null,
			{},
			true,
			{},
			null,
			{true: ["é"]}
		]
		true: {
			"": true
			$dollar: {
				for:  "\u0001"
				name: {}
			}
		}
		v: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	}
}
