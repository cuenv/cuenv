module: "example.com/m@v0"
language: version: "v0.18.0"
custom: "a.example": {
	$dollar: 'bytes'
	"_hidden": [
		{x1: [1e+2, 1, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "back\\slash", false]},
	]
	if:              'b\x00y'
	long_field_name: "\\(not interp)"
	null:            'é'
}
