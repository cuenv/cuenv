module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "self"
custom: "a.example": {
	$dollar: """
		multi
		line
		"""
	name:          12345678901234567890
	"needs-quote": 'é'
	null:          'bytes'
	"with space": [
		{"_hidden": "x"},
		"q\"uote",
		{
			UPPER: "#def": "x"
			for:          ["tab\there", 'é', true]
			"with space": true
		},
		0,
		'b\x00y'
	]
}
