module github.com/BjarneSeger/forskap/plugins/example/cmd/example

go 1.27.0

require (
	github.com/BjarneSeger/forskap/plugins/example v0.0.0
	github.com/BjarneSeger/forskap/sdk/go/standalone v0.1.0-rc.1
)

require (
	github.com/BjarneSeger/forskap/clients/go v1.4.0-rc.1 // indirect
	github.com/BjarneSeger/forskap/sdk/go v0.1.0-rc.1 // indirect
	github.com/clipperhouse/uax29/v2 v2.7.0 // indirect
	github.com/danieljoos/wincred v1.2.3 // indirect
	github.com/goccy/go-yaml v1.19.2 // indirect
	github.com/godbus/dbus/v5 v5.2.4 // indirect
	github.com/inconshreveable/mousetrap v1.1.0 // indirect
	github.com/mattn/go-runewidth v0.0.31 // indirect
	github.com/mittwald/cli-kit v0.16.0 // indirect
	github.com/rivo/uniseg v0.4.7 // indirect
	github.com/spf13/cobra v1.10.2 // indirect
	github.com/spf13/pflag v1.1.0 // indirect
	github.com/varlink/go v0.4.0 // indirect
	github.com/zalando/go-keyring v0.2.8 // indirect
	golang.org/x/mod v0.24.0 // indirect
	golang.org/x/sys v0.50.0 // indirect
	golang.org/x/term v0.48.0 // indirect
)

replace github.com/BjarneSeger/forskap/plugins/example => ../..

replace github.com/BjarneSeger/forskap/sdk/go => ../../../../sdk/go

replace github.com/BjarneSeger/forskap/sdk/go/standalone => ../../../../sdk/go/standalone

replace github.com/BjarneSeger/forskap/clients/go => ../../../../clients/go
