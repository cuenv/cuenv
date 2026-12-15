import "html"

result: {
	named: html.Unescape("&NotEqualTilde; &copy")
	numeric: html.Unescape("&#x80; &#xD800;")
	malformed: html.Unescape("&bogus; &#x;")
}
