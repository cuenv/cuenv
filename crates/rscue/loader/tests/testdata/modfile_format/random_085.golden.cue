module: "x.example/deep/path@v2"
language: version: "v0.9.0"
deps: {
	"a.example@v1": v:                       "v1.0.11"
	"a.example@v2": v:                       "v2.3.8"
	"b.example/x@v0": v:                     "v0.0.5"
	"b.example/x@v1": v:                     "v1.2.5"
	"z.example/very/long/module/path@v1": v: "v1.1.4"
}
custom: "other.example/tool": {
	$dollar: false
	null: {
		$dollar: UPPER: null
		if: 16
		long_field_name: {
			UPPER:           12345678901234567890
			a:               null
			long_field_name: {}
			x:               1e+2
			ü:               true
		}
		true: {}
		x:    "\u0001"
	}
	"with space": ""
}
