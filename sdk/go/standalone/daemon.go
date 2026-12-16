package standalone

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"

	client "github.com/BjarneSeger/forskap/clients/go"
	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/varlink/go/varlink"
)

type linkInfo struct {
	Account  string   `json:"account"`
	Binding  string   `json:"binding"`
	LoginID  string   `json:"login_id"`
	Revision string   `json:"revision"`
	Guard    string   `json:"guard"`
	Network  []string `json:"network"`
}

const adminInterface = "org.thehoster.forskapd.admin."

func dial(ctx context.Context) (*client.Client, error) {
	if !strings.HasPrefix(client.DefaultAddress(), "unix:") {
		return nil, errors.New("standalone integration requires a local Unix socket")
	}
	return client.Dial(ctx)
}

func admin(ctx context.Context, method string, params, out any) error {
	address := client.DefaultAddress()
	if !strings.HasPrefix(address, "unix:") {
		return errors.New("standalone administration requires a local Unix socket")
	}
	conn, err := varlink.NewConnection(ctx, address)
	if err != nil {
		return err
	}
	defer closeQuietly(conn)
	err = conn.Call(ctx, adminInterface+method, params, out)
	var failure *varlink.Error
	if errors.As(err, &failure) && failure.Name == adminInterface+"PluginError" {
		raw, ok := failure.Parameters.(*json.RawMessage)
		var problem client.PluginError
		if ok && raw != nil && json.Unmarshal(*raw, &problem) == nil {
			return &problem
		}
	}
	return err
}

func (a *app) manage(ctx context.Context, action string, options any) (linkInfo, error) {
	var response struct {
		Result linkInfo `json:"result"`
	}
	err := admin(ctx, "ManagePlugin", map[string]any{"action": action, "plugin": a.m.Name, "options": options}, &response)
	return response.Result, err
}

func compatible(cmd sdk.Command, d client.PluginDescriptor) bool {
	for _, c := range d.Commands {
		if slices.Equal(c.Path, cmd.Path) {
			return int64(cmd.SchemaVersion) == c.Schema_version && (c.Action == nil) == (cmd.Action == nil)
		}
	}
	return false
}

func (a *app) inspect(ctx context.Context, c *client.Client, cmd *sdk.Command) (linkInfo, error) {
	desc, err := c.DescribePlugin(ctx, a.m.Name)
	if err != nil {
		return linkInfo{}, err
	}
	if desc.Descriptor.Name != a.m.Name || desc.Revision == "" {
		return linkInfo{}, errors.New("invalid plugin descriptor")
	}
	if cmd != nil {
		if !compatible(*cmd, desc.Descriptor) {
			return linkInfo{}, errors.New("incompatible plugin command, check the installed version")
		}
	} else {
		for _, spec := range a.m.Commands {
			if !compatible(spec, desc.Descriptor) {
				return linkInfo{}, fmt.Errorf("incompatible installed command %q", spec.Path)
			}
		}
	}
	info, err := a.manage(ctx, "link_info", struct{}{})
	if err != nil {
		return linkInfo{}, err
	}
	if info.Guard == "" || info.Revision != desc.Revision {
		return linkInfo{}, errors.New("plugin changed during discovery or daemon lacks standalone support")
	}
	return info, nil
}

func sameOrigins(a, b []string) bool {
	left, right := slices.Clone(a), slices.Clone(b)
	slices.Sort(left)
	slices.Sort(right)
	return slices.Equal(left, right)
}

func (a *app) destination(ctx context.Context, info linkInfo) error {
	var full struct {
		Descriptor sdk.Manifest `json:"descriptor"`
		Revision   string       `json:"revision"`
	}
	if err := admin(ctx, "DescribePlugin", map[string]string{"plugin": a.m.Name}, &full); err != nil {
		return err
	}
	if full.Revision != info.Revision || full.Descriptor.Name != a.m.Name || schema(full.Descriptor) != schema(a.m) || !sameOrigins(info.Network, a.m.Origins) {
		return errors.New("installed plugin credentials, origins or grants differ from the standalone CLI")
	}
	return nil
}

func (a *app) remote(ctx context.Context, s state, in invocation) (commandReply, error) {
	c, err := dial(ctx)
	if err != nil {
		return commandReply{}, fmt.Errorf("cannot reach forskapd, use --standalone for direct access: %w", err)
	}
	defer closeQuietly(c)
	info, err := a.inspect(ctx, c, &in.Command)
	if err != nil {
		return commandReply{}, err
	}
	if info.Binding != s.Binding || s.Binding == "" {
		return commandReply{}, errors.New("the integration changed, check integration status")
	}
	if len(a.m.Credentials) > 0 && info.Account == "" {
		return commandReply{}, fmt.Errorf("login required, run %s auth login", a.m.Name)
	}
	args, err := json.Marshal(in.Args)
	if err != nil {
		return commandReply{}, err
	}
	// A guarded revision also pins the account and installation. Old daemons
	// reject an unfamiliar revision before executing anything.
	opts := client.PluginInvokeOptions{Revision: &info.Guard, Offline: &in.Offline, Refresh: &in.Refresh}
	out, err := c.InvokePlugin(ctx, a.m.Name, in.Command.Path, args, &opts)
	var failure *client.PluginError
	if len(out.Result) == 0 && err == nil {
		err = errors.New("empty daemon reply")
	}
	if err != nil && in.Command.Action != nil && !errors.As(err, &failure) {
		return commandReply{}, fmt.Errorf("write outcome unknown, check the service and queue before retrying: %w", err)
	}
	return commandReply{Result: out.Result, Warnings: out.Warnings}, err
}
