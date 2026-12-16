// Package standalone builds a native CLI from a forskap plugin.
package standalone

import (
	client "github.com/BjarneSeger/forskap/clients/go"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

type invocation struct {
	Command                                     sdk.Command
	Args                                        map[string]any
	Standalone, RequireDaemon, Offline, Refresh bool
	Output                                      string
}
type commandReply = client.PluginResult
type localSession struct {
	Account     string
	Credentials map[string]string
	Settings    map[string]any
	Now         time.Time
	Timezone    string
	Renew       func(map[string]string) error
	beforeWrite func() error
}
