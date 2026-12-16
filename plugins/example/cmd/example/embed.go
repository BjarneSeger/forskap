//go:build embed_wasm

package main

import _ "embed"

//go:embed plugin.wasm
var artifact []byte
