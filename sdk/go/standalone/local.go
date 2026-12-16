package standalone

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strconv"
	"strings"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

type localRow = map[string]any

type localRuntime struct {
	plugin      *sdk.Plugin
	session     localSession
	credentials []sdk.Credential
	schemas     map[string]sdk.Resource
	producers   map[string]sdk.Job
	rows        map[string][]localRow
}

func local(ctx context.Context, plugin *sdk.Plugin, in invocation, session localSession) (commandReply, error) {
	if in.Offline || in.RequireDaemon {
		return commandReply{}, errors.New("standalone mode cannot serve cached reads, queue writes or require a daemon")
	}
	m, err := plugin.Describe()
	if err != nil {
		return commandReply{}, err
	}
	cmd := in.Command
	if id, ok := in.Args[cmd.AccountArg]; cmd.AccountArg != "" && ok && id != session.Account {
		return commandReply{}, errors.New("requested account differs from the active login")
	}
	if session.Now.IsZero() {
		session.Now = time.Now()
	}
	if session.Timezone == "" {
		session.Timezone = session.Now.Location().String()
	}
	if in.Args == nil {
		in.Args = map[string]any{}
	}
	r := localRuntime{
		plugin: plugin, session: session, credentials: m.Credentials,
		schemas:   make(map[string]sdk.Resource),
		producers: make(map[string]sdk.Job),
		rows:      make(map[string][]localRow),
	}
	for _, schema := range m.Resources {
		r.schemas[schema.Name] = schema
	}
	for _, job := range m.Jobs {
		for _, out := range job.Outputs {
			if _, found := r.producers[out.Resource]; found {
				return commandReply{}, fmt.Errorf("multiple jobs produce %s", out.Resource)
			}
			r.producers[out.Resource] = job
		}
	}
	data := map[string]any{}
	for _, input := range cmd.Inputs {
		if err := r.load(ctx, input.Resource, in); err != nil {
			return commandReply{}, err
		}
		data[input.Name], err = localSelect(r.rows[input.Resource], r.schemas[input.Resource], input, in.Args)
		if err != nil {
			return commandReply{}, fmt.Errorf("input %s: %w", input.Name, err)
		}
	}
	if err := ctx.Err(); err != nil {
		return commandReply{}, err
	}
	if cmd.Action != nil {
		return r.action(ctx, in, data)
	}
	if cmd.Handler == "" {
		return localResult(data, cmd.Result)
	}
	query := sdk.QueryInput[localRow, localRow]{Args: in.Args, Data: data, Settings: session.Settings}
	var result localRow
	if err := r.call(ctx, "query", cmd.Handler, query, &result); err != nil {
		return commandReply{}, err
	}
	return localResult(result, cmd.Result)
}

func localConvert(value, out any) error {
	raw, err := json.Marshal(value)
	if err != nil {
		return err
	}
	d := json.NewDecoder(bytes.NewReader(raw))
	d.UseNumber()
	return d.Decode(out)
}

func (r *localRuntime) call(ctx context.Context, operation, handler string, input, out any) error {
	request, err := json.Marshal(map[string]any{"protocol": sdk.Protocol, "operation": operation, "handler": handler, "input": input})
	if err != nil {
		return err
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	value, err := r.plugin.Dispatch(request)
	if err == nil {
		err = localConvert(value, out)
	}
	if operation == "execute" && err != nil {
		return &ActionError{Failure: sdk.Ambiguous}
	}
	if err != nil && (operation == "authenticate" || operation == "fetch") {
		return errors.New("plugin handler failed")
	}
	return err
}

func localResult(result localRow, fields map[string]string) (commandReply, error) {
	for name, ty := range fields {
		if !localValid(result[name], ty) {
			return commandReply{}, fmt.Errorf("invalid result field %s", name)
		}
	}
	raw, err := json.Marshal(result)
	return commandReply{Result: raw}, err
}

// Loading one job fills all its outputs, including empty child partitions.
func (r *localRuntime) load(ctx context.Context, name string, in invocation) error {
	if _, ok := r.rows[name]; ok {
		return nil
	}
	job, ok := r.producers[name]
	if !ok {
		return fmt.Errorf("no job produces %s", name)
	}
	for _, out := range job.Outputs {
		if out.Mode != "replace" {
			return fmt.Errorf("job %s: standalone mode only supports replace snapshots, got %q", job.Name, out.Mode)
		}
		if _, ok := r.schemas[out.Resource]; !ok {
			return fmt.Errorf("unknown resource %s", out.Resource)
		}
	}
	parents := []localRow{nil}
	if job.Foreach != "" {
		if r.producers[job.Foreach].Foreach != "" {
			return errors.New("nested foreach jobs are unsupported")
		}
		if err := r.load(ctx, job.Foreach, in); err != nil {
			return err
		}
		parents = r.rows[job.Foreach]
	}
	s := r.session
	fetch := sdk.FetchInput{Account: s.Account, Credentials: s.Credentials, Settings: s.Settings,
		Full: true, Now: s.Now.Format(time.RFC3339Nano), Timezone: s.Timezone}
	if job.WindowDays > 0 {
		first, last, err := localWindow(job, in, s)
		if err != nil {
			return err
		}
		fetch.First, fetch.Last = first, last
	}
	for _, out := range job.Outputs {
		r.rows[out.Resource] = []localRow{}
	}
	for _, parent := range parents {
		fetch.Parent, _ = json.Marshal(parent)
		var snapshot sdk.FetchResult[map[string][]localRow]
		if err := r.call(ctx, "fetch", job.Handler, fetch, &snapshot); err != nil {
			return fmt.Errorf("fetch %s: %w", job.Name, err)
		}
		if len(snapshot.Deletes) > 0 || len(snapshot.Resources) != len(job.Outputs) {
			return fmt.Errorf("job %s returned an invalid snapshot", job.Name)
		}
		for _, out := range job.Outputs {
			rows, err := localRows(snapshot.Resources[out.Resource], r.schemas[out.Resource], out, fetch)
			if err != nil {
				return fmt.Errorf("resource %s: %w", out.Resource, err)
			}
			r.rows[out.Resource] = append(r.rows[out.Resource], rows...)
		}
	}
	return nil
}

func localRows(rows []localRow, schema sdk.Resource, out sdk.Output, fetch sdk.FetchInput) ([]localRow, error) {
	if rows == nil {
		return nil, errors.New("expected an array of rows")
	}
	// The daemon scans JSON-encoded keys before applying a stable sort.
	keyed := make(map[string]localRow, len(rows))
	key := make([]any, len(schema.Keys))
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	for _, row := range rows {
		if row == nil {
			return nil, errors.New("expected row object")
		}
		for name := range row {
			if _, ok := schema.Fields[name]; !ok {
				return nil, fmt.Errorf("unknown field %s", name)
			}
		}
		for name, ty := range schema.Fields {
			v, ok := row[name]
			if (!ok && !strings.HasSuffix(ty, "?")) || !localValid(v, ty) {
				return nil, fmt.Errorf("invalid field %s", name)
			}
		}
		if out.DateField != "" {
			date, _ := row[out.DateField].(string)
			if len(date) < 10 || !localValid(date[:10], "date") || sdk.Date(date[:10]) < fetch.First || sdk.Date(date[:10]) > fetch.Last {
				return nil, errors.New("invalid or out-of-range date")
			}
		}
		for i, field := range schema.Keys {
			switch row[field].(type) {
			case string, json.Number, bool:
				key[i] = row[field]
			default:
				return nil, fmt.Errorf("invalid key field %s", field)
			}
		}
		buf.Reset()
		if err := enc.Encode(key); err != nil {
			return nil, err
		}
		id := buf.String()
		if keyed[id] != nil {
			return nil, errors.New("duplicate key")
		}
		keyed[id] = row
	}
	for i, key := range slices.Sorted(maps.Keys(keyed)) {
		rows[i] = keyed[key]
	}
	return rows, nil
}

func localWindow(job sdk.Job, in invocation, s localSession) (sdk.Date, sdk.Date, error) {
	zone, err := time.LoadLocation(s.Timezone)
	if err != nil {
		return "", "", err
	}
	// Do calendar arithmetic on dates to avoid DST offsets.
	y, m, d := s.Now.In(zone).Date()
	last := time.Date(y, m, d, 0, 0, 0, 0, time.UTC)
	first := last.AddDate(0, 0, 1-int(job.WindowDays))
	limit := max(job.MaxDays, job.WindowDays)
	invalid := fmt.Errorf("use a day count, Nd, Nw or YYYY-MM-DD (up to %d days)", limit)
	if value, ok := in.Args[in.Command.RangeArg]; in.Command.RangeArg != "" && ok {
		arg, _ := value.(string)
		if start, err := time.Parse(time.DateOnly, arg); err == nil {
			first = start
		} else {
			n, week := strings.CutSuffix(arg, "w")
			if !week {
				n = strings.TrimSuffix(arg, "d")
			}
			days, err := strconv.ParseUint(n, 10, 32)
			if week {
				days *= 7
			}
			if err != nil || days < 1 || days > uint64(limit) {
				return "", "", invalid
			}
			first = last.AddDate(0, 0, 1-int(days))
		}
		if first.After(last) || first.Before(last.AddDate(0, 0, 1-int(limit))) {
			return "", "", invalid
		}
	}
	return sdk.Date(first.Format(time.DateOnly)), sdk.Date(last.Format(time.DateOnly)), nil
}
