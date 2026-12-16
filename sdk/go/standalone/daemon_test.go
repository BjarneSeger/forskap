package standalone

import (
	"bufio"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	client "github.com/BjarneSeger/forskap/clients/go"
	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

func TestCompatible(t *testing.T) {
	spec := sdk.Command{Path: []string{"book"}, SchemaVersion: 1, Action: &sdk.Action{}}
	for _, remote := range []client.PluginCommand{
		{Path: spec.Path, Schema_version: 2, Action: &client.PluginAction{}},
		{Path: spec.Path, Schema_version: 1},
		{Path: []string{"cancel"}, Schema_version: 1, Action: &client.PluginAction{}},
	} {
		if compatible(spec, client.PluginDescriptor{Commands: []client.PluginCommand{remote}}) {
			t.Fatal("accepted incompatible command")
		}
	}
}

func TestLostWriteReply(t *testing.T) {
	if os.Getenv("FORSKAP_SMOKE") != "1" {
		t.Skip("requires Unix sockets")
	}
	a := app{dir: t.TempDir(), m: sdk.Manifest{Name: "sample"}}
	socket := filepath.Join(a.dir, "test.sock")
	t.Setenv("FORSKAPD_SOCKET", "unix:"+socket)
	listener, err := net.Listen("unix", socket)
	if err != nil {
		t.Fatal(err)
	}
	defer closeQuietly(listener)
	if err := a.save(state{LoginID: idString(), Schema: schema(a.m), Binding: "active"}); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() {
		_, err := a.invoke(t.Context(), invocation{Command: sdk.Command{Path: []string{"book"}, SchemaVersion: 1, Action: &sdk.Action{}}, Args: map[string]any{}})
		done <- err
	}()
	accept := func() net.Conn {
		t.Helper()
		if err := listener.(*net.UnixListener).SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
			t.Fatal(err)
		}
		c, err := listener.Accept()
		if err != nil {
			t.Fatal(err)
		}
		if err := c.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { closeQuietly(c) })
		return c
	}
	read := func(c net.Conn, method string) string {
		t.Helper()
		raw, err := bufio.NewReader(c).ReadString(0)
		if err != nil || !strings.Contains(raw, method) {
			t.Fatalf("expected %s: %v %q", method, err, raw)
		}
		return raw
	}
	reply := func(c net.Conn, data string) {
		t.Helper()
		if _, err := c.Write(append([]byte(data), 0)); err != nil {
			t.Fatal(err)
		}
	}
	public := accept()
	read(public, "DescribePlugin")
	reply(public, `{"parameters":{"revision":"wasm","descriptor":{"name":"sample","commands":[{"path":["book"],"schema_version":1,"action":{}}]}}}`)
	private := accept()
	read(private, "link_info")
	reply(private, `{"parameters":{"result":{"revision":"wasm","guard":"account-pin","binding":"active"}}}`)
	raw := read(public, "InvokePlugin")
	var call struct {
		Parameters struct{ Options client.PluginInvokeOptions }
	}
	if err := json.Unmarshal([]byte(strings.TrimSuffix(raw, "\x00")), &call); err != nil {
		t.Fatal(err)
	}
	if rev := call.Parameters.Options.Revision; rev == nil || *rev != "account-pin" {
		t.Fatal("unpinned write")
	}
	if err := public.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-done:
		if err == nil || !strings.Contains(err.Error(), "outcome unknown") {
			t.Fatalf("expected an uncertain outcome, got %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("stalled after a lost reply")
	}
}
