module: "example.com/m@v0"
language: version: "v0.18.0"
source: kind:      "git"
deps: "foo.example/bar@v0": v: "v0.0.11"
custom: {
	"a.example": {}
	legacy: {
		$dollar: 15
		true: {
			"#def": {
				name: true: -7
				ü: 1
			}
			$dollar: ["q\"uote"]
			UPPER: x1: {
				"#def": "#{hash}"
				a:      null
				if:     "tab\there"
				x: """
					multi
					line
					"""
				x1: 'b\x00y'
			}
			b:    [0, true, []]
			true: {}
		}
		x: false
	}
}
