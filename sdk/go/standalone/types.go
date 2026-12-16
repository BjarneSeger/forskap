// Package standalone builds a native CLI from a forskap plugin.
package standalone

import (
	"encoding/json"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

type invocation struct {
	Command                                     sdk.Command
	Args                                        map[string]any
	Standalone, RequireDaemon, Offline, Refresh bool
	Output                                      string
}
type commandReply struct {
	Result   json.RawMessage
	Warnings []string
}
type localSession struct {
	Account     string
	Credentials map[string]string
	Settings    map[string]any
	Now         time.Time
	Timezone    string
	Renew       func(map[string]string) error
	beforeWrite func() error
}
