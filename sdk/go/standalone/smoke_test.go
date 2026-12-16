//go:build linux

package standalone_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/goccy/go-yaml"
	"golang.org/x/sys/unix"
)

func smokeCheck(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func smokeOutput(t *testing.T, cmd *exec.Cmd) string {
	t.Helper()
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		t.Fatalf("%s: %v\n%s%s", cmd, err, out, stderr.String())
	}
	return strings.TrimSpace(string(out))
}

// Give the installer and the native CLI the same private controlling terminal.
func smokeTTY(t *testing.T, cmd *exec.Cmd, prompts ...string) string {
	t.Helper()
	return smokeReview(t, cmd, false, prompts...)
}

func smokeReview(t *testing.T, cmd *exec.Cmd, cancelLast bool, prompts ...string) string {
	t.Helper()
	master, err := os.OpenFile("/dev/ptmx", os.O_RDWR|unix.O_NOCTTY, 0)
	smokeCheck(t, err)
	defer func() { smokeCheck(t, master.Close()) }()
	fd := int(master.Fd())
	smokeCheck(t, unix.IoctlSetPointerInt(fd, unix.TIOCSPTLCK, 0))
	number, err := unix.IoctlGetInt(fd, unix.TIOCGPTN)
	smokeCheck(t, err)
	smokeCheck(t, unix.IoctlSetWinsize(fd, unix.TIOCSWINSZ, &unix.Winsize{Row: 30, Col: 120}))
	slave, err := os.OpenFile(fmt.Sprintf("/dev/pts/%d", number), os.O_RDWR|unix.O_NOCTTY, 0)
	smokeCheck(t, err)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = slave, slave, slave
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true, Setctty: true}
	cmd.Cancel = func() error { return syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL) }
	err = cmd.Start()
	smokeCheck(t, slave.Close())
	smokeCheck(t, err)
	var log strings.Builder
	r := bufio.NewReader(master)
	for {
		b, err := r.ReadByte()
		if err != nil {
			break
		}
		log.WriteByte(b)
		if len(prompts) > 0 && strings.HasSuffix(log.String(), prompts[0]) {
			answer := "y\r"
			if cancelLast && len(prompts) == 1 {
				answer = "n\r"
			}
			if _, err := master.WriteString(answer); err != nil {
				t.Error(err)
				break
			}
			prompts = prompts[1:]
		}
	}
	if err := cmd.Wait(); (err != nil) != cancelLast || len(prompts) != 0 {
		t.Fatalf("%s: %v, unanswered %q\n%s", cmd, err, prompts, log.String())
	}
	return log.String()
}

// FORSKAP_SMOKE=1 go test -count=1 -run TestStandaloneSmoke
func TestStandaloneSmoke(t *testing.T) {
	if os.Getenv("FORSKAP_SMOKE") != "1" {
		t.Skip("set FORSKAP_SMOKE=1 after building forskap and forskapd")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Minute)
	defer cancel()
	root, err := filepath.Abs("../../..")
	smokeCheck(t, err)
	dir := t.TempDir()
	smokeCheck(t, os.Chmod(dir, 0700))
	bin := filepath.Join(root, "target/debug")
	socket := filepath.Join(dir, "demo.sock")
	command := func(path string, args ...string) *exec.Cmd {
		cmd := exec.CommandContext(ctx, path, args...)
		cmd.Dir = dir
		cmd.Env = []string{
			"PATH=" + bin, "HOME=" + dir, "TMPDIR=" + dir, "NO_COLOR=1", "TERM=xterm",
			"XDG_RUNTIME_DIR=" + dir, "XDG_CONFIG_HOME=" + dir + "/config",
			"XDG_DATA_HOME=" + dir + "/data", "XDG_STATE_HOME=" + dir + "/state",
			"XDG_CACHE_HOME=" + dir + "/cache", "FORSKAPD_SOCKET=unix:" + socket,
		}
		return cmd
	}

	// Overlay the embed input so concurrent builds never share generated files.
	src := filepath.Join(root, "plugins/example")
	cli := filepath.Join(bin, "forskap")
	example := filepath.Join(dir, "example")
	build := command(cli, "plugin", "build", ".", "-o", dir+"/plugin.wasm")
	build.Dir = src
	build.Env = append(build.Env, "PATH="+os.Getenv("PATH"), "GOWORK=off", "GOENV=off",
		"GOTOOLCHAIN=local", "GOFLAGS=-mod=readonly", "GOPROXY=off", "GOCACHE="+os.Getenv("GOCACHE"),
		"GOMODCACHE="+smokeOutput(t, exec.CommandContext(ctx, "go", "env", "GOMODCACHE")))
	smokeOutput(t, build)
	overlay, err := json.Marshal(map[string]any{"Replace": map[string]string{"plugin.wasm": dir + "/plugin.wasm"}})
	smokeCheck(t, err)
	smokeCheck(t, os.WriteFile(dir+"/overlay.json", overlay, 0600))
	native := command("go", "build", "-trimpath", "-tags=embed_wasm", "-overlay="+dir+"/overlay.json", "-o", example, ".")
	native.Dir, native.Env = src+"/cmd/example", build.Env
	smokeOutput(t, native)

	daemon := command(bin+"/forskapd", "--dry-run", "--socket", socket)
	daemon.Env = append(daemon.Env, "FORSKAPD_LOG=warn")
	ready, err := daemon.StdoutPipe()
	smokeCheck(t, err)
	daemon.Stderr = os.Stderr
	smokeCheck(t, daemon.Start())
	stop := func() {
		if daemon.ProcessState == nil {
			if err := daemon.Process.Kill(); err != nil {
				t.Error(err)
			}
			_ = daemon.Wait() // Killed deliberately.
		}
	}
	defer stop()
	address, err := bufio.NewReader(ready).ReadString('\n')
	smokeCheck(t, err)
	if strings.TrimSpace(address) != "unix:"+socket {
		t.Fatalf("unexpected daemon address %q", address)
	}

	run := func(line string) string {
		t.Helper()
		return smokeOutput(t, command(example, strings.Fields(line)...))
	}
	reject := func(line, reason string) {
		t.Helper()
		cmd := command(example, strings.Fields(line)...)
		var stderr bytes.Buffer
		cmd.Stderr = &stderr
		out, err := cmd.Output()
		if err == nil || len(out) != 0 || !strings.Contains(stderr.String(), reason) {
			t.Fatalf("%s: expected failure containing %q, got %v\n%s%s", cmd, reason, err, out, stderr.String())
		}
	}
	checkItems := func(data string) {
		t.Helper()
		var got, want any
		smokeCheck(t, json.Unmarshal([]byte(data), &got))
		smokeCheck(t, json.Unmarshal([]byte(`{"result":{"items":[{"name":"gamma","state":"open","points":8},{"name":"delta","state":"open","points":3}]},"warnings":[]}`), &want))
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("unexpected items: %s", data)
		}
	}
	checkItems(run("list -o json"))
	reject("list --require-daemon", "integration enable")
	reject("list --offline", "integration enable")
	reject("integration enable", "interactive terminal")
	for _, want := range []bool{true, false} {
		out := smokeTTY(t, command(example, "stats"))
		if strings.Contains(out, "integration enable") != want {
			t.Fatalf("expected discovery hint=%v, got %q", want, out)
		}
	}
	const linkPrompt = "Enable integration? [y/N]"
	cancelled := smokeReview(t, command(example, "integration", "enable"), true, "Install example with these grants?", linkPrompt)
	if !strings.Contains(cancelled, "cancelled") || run("integration status") != "Standalone" {
		t.Fatal("cancelling the link should leave the CLI independent")
	}
	smokeTTY(t, command(example, "integration", "enable"), linkPrompt)
	checkItems(run("list --require-daemon --refresh -o json"))
	checkItems(smokeOutput(t, command(cli, "example", "list", "--offline", "-o", "json")))
	checkItems(run("list --standalone -o json"))
	data, err := yaml.YAMLToJSON([]byte(run("list --offline -o yaml")))
	smokeCheck(t, err)
	checkItems(string(data))
	if got := run("stats -o text"); got != "5 items worth 19 points" {
		t.Fatal(got)
	}
	smokeOutput(t, command(cli, "plugin", "disable", "example"))
	reject("list", "disabled")
	smokeOutput(t, command(cli, "plugin", "enable", "example"))
	smokeTTY(t, command(example, "integration", "disable"), "[y/N]")
	reject("list --require-daemon", "integration enable")
	checkItems(run("list -o json"))
	smokeTTY(t, command(example, "integration", "enable"), linkPrompt)
	checkItems(run("list --refresh -o json"))
	stop()
	reject("list", "--standalone")
	checkItems(run("list --standalone -o json"))
	if !strings.Contains(run("list --help"), "--state") || !strings.Contains(run("__complete list --state cl"), "closed") {
		t.Fatal("missing local help or completion during outage")
	}
}
