// want: infrastructure.state.s3.context: field not allowed
package compat

import "github.com/cuenv/cuenv/schema"

schema.#Project

name: "reject"

infrastructure: state: s3: {
	bucket:          "bucket-1"
	region:          "auto"
	accessKeyId:     "a"
	secretAccessKey: "s"
	context: apply: accessKeyId: "x"
}
