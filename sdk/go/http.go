package forskap

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strconv"
)

// ErrNotConnected means the host could not connect on the initial request.
// A failed redirect cannot rule out a committed write on a previous hop.
var ErrNotConnected = errors.New("host HTTP connection failed before sending")

func decodeResponse(req *http.Request, data []byte) (*http.Response, error) {
	var reply struct {
		NotConnected bool `json:"not_connected"`
		Error        string
		Status       int
		Headers      http.Header
		Body         []byte
	}
	if err := json.Unmarshal(data, &reply); err != nil {
		return nil, err
	}
	if reply.Error != "" {
		if reply.NotConnected && reply.Status == 0 && req.Response == nil {
			return nil, ErrNotConnected
		}
		return nil, errors.New(reply.Error)
	}
	if len(reply.Body) > 4<<20 {
		return nil, errors.New("provider response too large")
	}
	headers := make(http.Header)
	for k, values := range reply.Headers {
		for _, v := range values {
			headers.Add(k, v)
		}
	}
	return &http.Response{
		Status:        strconv.Itoa(reply.Status) + " " + http.StatusText(reply.Status),
		StatusCode:    reply.Status,
		Header:        headers,
		Body:          io.NopCloser(bytes.NewReader(reply.Body)),
		ContentLength: int64(len(reply.Body)),
		Request:       req,
	}, nil
}
