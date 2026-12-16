//go:build wasip1 && wasm

package forskap

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"unsafe"
)

//go:wasmimport forskap_v1 http_exchange
//go:noescape
func exchange(request unsafe.Pointer, length uint32, response unsafe.Pointer, capacity uint32) int32

// Transport routes HTTP through the host's provider-specific origin policy.
type Transport struct{}

func (Transport) RoundTrip(req *http.Request) (*http.Response, error) {
	body := []byte{}
	if req.Body != nil {
		defer func() { _ = req.Body.Close() }()
		var err error
		body, err = io.ReadAll(io.LimitReader(req.Body, (4<<20)+1))
		if err != nil {
			return nil, err
		}
		if len(body) > 4<<20 {
			return nil, errors.New("provider request too large")
		}
	}
	message, err := json.Marshal(struct {
		Method  string      `json:"method"`
		URL     string      `json:"url"`
		Headers http.Header `json:"headers"`
		Body    []byte      `json:"body"`
	}{req.Method, req.URL.String(), req.Header, body})
	if err != nil {
		return nil, err
	}
	if len(message) > maxMessage {
		return nil, errors.New("HTTP request exceeds 8 MiB")
	}
	buffer := make([]byte, maxMessage)
	n := exchange(unsafe.Pointer(&message[0]), uint32(len(message)), unsafe.Pointer(&buffer[0]), uint32(len(buffer)))
	if n < 0 || int(n) > len(buffer) {
		return nil, errors.New("invalid host response")
	}
	return decodeResponse(req, buffer[:n])
}
