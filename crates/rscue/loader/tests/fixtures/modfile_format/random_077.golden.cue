module: "example.com/m"
language: version: "v0.12.0"
source: kind:      "git"
custom: {
	"other.example/tool": UPPER: {
		$dollar: [-7]
		null:    -7
		ü:       12345678901234567890
	}
	"x.example": ü: true
}
