package schema

// 1Password secret reference
#OnePasswordRef: #Secret & {
	resolver: "onepassword"
	ref:      string // "op://vault/item/field" or "op://vault/item/section/field"
}
