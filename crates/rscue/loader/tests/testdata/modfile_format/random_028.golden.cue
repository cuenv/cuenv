module: "x.example/deep/path@v2"
language: version: "v0.12.0"
source: kind:      "self"
custom: {
	"other.example/tool": {
		"":      12345678901234567890
		$dollar: null
		a:       [{}, 'é']
		"with space": [
			[
				{ü: null}, {
					b:    1
					name: "'single'"
					null: 12345678901234567890
				},
				12345678901234567890,
				-1,
				false,
				{
					"_hidden": "#{hash}"
					if:        "é"
				}, ["#{hash}", "x"],
				1000,
				[], [],
				42,
				0
			],
			null
		]
		x: [{b: ""}, 1]
	}
	"x.example": {
		a: {}
		ü: -2.5e-8
	}
}
