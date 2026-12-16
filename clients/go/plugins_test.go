package orgthehosterforskapd_test

import (
	"bufio"
	"encoding/json"
	"errors"
	"io"
	"net"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	forskap "github.com/BjarneSeger/forskap/clients/go"
)

func TestPublicPluginClient(t *testing.T) {
	closeAfter := func(c io.Closer) {
		t.Cleanup(func() {
			if err := c.Close(); err != nil {
				t.Error(err)
			}
		})
	}
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "rpc")
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	closeAfter(listener)
	client, err := forskap.DialAddress(ctx, "unix:"+path)
	if err != nil {
		t.Fatal(err)
	}
	closeAfter(client)
	peer, err := listener.Accept()
	if err != nil {
		t.Fatal(err)
	}
	closeAfter(peer)
	if err := peer.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	reader := bufio.NewReader(peer)
	// Stage one reply, then inspect the request written by the public client.
	reply := func(frame string) {
		t.Helper()
		if _, err := peer.Write([]byte(frame + "\x00")); err != nil {
			t.Fatal(err)
		}
	}
	request := func(method, params string) {
		t.Helper()
		frame, err := reader.ReadBytes(0)
		if err != nil {
			t.Fatal(err)
		}
		var got struct {
			Method     string
			Parameters any
		}
		if err := json.Unmarshal(frame[:len(frame)-1], &got); err != nil {
			t.Fatal(err)
		}
		var want any
		if err := json.Unmarshal([]byte(params), &want); err != nil {
			t.Fatal(err)
		}
		if got.Method != "org.thehoster.forskapd."+method || !reflect.DeepEqual(got.Parameters, want) {
			t.Fatalf("unexpected request %s", frame)
		}
	}

	reply(`{"parameters":{"plugins":[{"name":"demo","version":"2","about":"Demo"}]}}`)
	plugins, err := client.ListPlugins(ctx)
	if err != nil || len(plugins) != 1 || plugins[0].Name != "demo" {
		t.Fatalf("list = %+v, %v", plugins, err)
	}
	request("ListPlugins", "null")

	reply(`{"parameters":{"descriptor":{"name":"demo","version":"2","about":"Demo",
		"resources":[],"commands":[{"path":["add","item"],"schema_version":7,
		"action":{"queue":true},"arguments":[],"inputs":[],"result":{"id":"uint64"},
		"widgets":[],"range_arg":"","about":"Add"}]},"revision":"abc"}}`)
	description, err := client.DescribePlugin(ctx, plugins[0].Name)
	if err != nil || len(description.Descriptor.Commands) != 1 {
		t.Fatalf("describe = %+v, %v", description, err)
	}
	request("DescribePlugin", `{"plugin":"demo"}`)
	command := description.Descriptor.Commands[0]
	if command.Schema_version != 7 || command.Action == nil || !command.Action.Queue || command.Result["id"] != "uint64" {
		t.Fatalf("command = %+v", command)
	}

	reply(`{"parameters":{"result":{"id":18446744073709551615},"warnings":["stale"]}}`)
	result, err := client.InvokePlugin(ctx, "demo", command.Path, nil, nil)
	if err != nil || string(result.Result) != `{"id":18446744073709551615}` || !reflect.DeepEqual(result.Warnings, []string{"stale"}) {
		t.Fatalf("invoke = %s, %v, %v", result.Result, result.Warnings, err)
	}
	request("InvokePlugin", `{"plugin":"demo","command":["add","item"],"arguments":{}}`)

	for _, data := range []string{
		`{"result":{},"queued":{"id":"a"}}`, `{}`, `{"result":[]}`, `{"queued":{"id":""}}`,
	} {
		reply(`{"parameters":` + data + `}`)
		if _, err := client.InvokePlugin(ctx, "demo", command.Path, nil, nil); err == nil {
			t.Fatalf("accepted %s", data)
		}
		request("InvokePlugin", `{"plugin":"demo","command":["add","item"],"arguments":{}}`)
	}
	reply(`{"parameters":{"queued":{"id":"a"},"warnings":[]}}`)
	receipt, err := client.InvokePlugin(ctx, "demo", command.Path, nil, nil)
	if err != nil || receipt.Queued == nil || receipt.Queued.Id != "a" || receipt.Result != nil {
		t.Fatalf("receipt %+v %v", receipt, err)
	}
	request("InvokePlugin", `{"plugin":"demo","command":["add","item"],"arguments":{}}`)
	reply(`{"error":"org.thehoster.forskapd.PluginError","parameters":{"code":"stale_descriptor","message":"changed"}}`)
	offline := true
	options := &forskap.PluginInvokeOptions{Revision: &description.Revision, Offline: &offline}
	_, err = client.InvokePlugin(ctx, "demo", command.Path, json.RawMessage(`{"item":"x"}`), options)
	var failure *forskap.PluginError
	if !errors.As(err, &failure) || failure.Code != forskap.PluginStaleDescriptor || failure.Message != "changed" {
		t.Fatalf("error = %v", err)
	}
	request("InvokePlugin", `{"plugin":"demo","command":["add","item"],"arguments":{"item":"x"},"options":{"revision":"abc","offline":true}}`)
}
