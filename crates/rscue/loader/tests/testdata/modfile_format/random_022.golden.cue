module: "example.com/m"
language: version: "v0.18.0"
source: kind:      "self"
custom: "x.example": {
	"": {
		$dollar: ""
		UPPER:   "\\(not interp)"
		"needs-quote": name: ["x", 'b\x00y', false, 12345678901234567890, 1e+2]
		true: null
		ü:    null
	}
	$dollar: [
		false,
		['bytes', null, ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 'b\x00y', false]],
	]
}
