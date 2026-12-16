//go:build !wasip1

package forskap

import (
	"errors"
	"net/http"
)

// Transport fails closed natively. Inject a fixture RoundTripper in tests.
type Transport struct{}

func (Transport) RoundTrip(req *http.Request) (*http.Response, error) {
	if req.Body != nil {
		_ = req.Body.Close()
	}
	return nil, errors.New("host HTTP requires WASI")
}
