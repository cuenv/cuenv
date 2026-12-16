module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "self"
custom: {
	"a.example": {
		a: []
		ü: ['bytes', -2.5e-8, 0.000001]
	}
	legacy: {
		UPPER: [{x: $dollar: 'b\x00y'}]
		b:     null
	}
}
