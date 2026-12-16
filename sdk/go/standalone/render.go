package standalone

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"maps"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/mittwald/cli-kit/format"
	"github.com/mittwald/cli-kit/table"
	"github.com/mittwald/cli-kit/term"
)

func renderReply(out io.Writer, output format.Format, spec sdk.Command, reply commandReply) error {
	if reply.Warnings == nil {
		reply.Warnings = []string{}
	}
	if output.IsStructured() {
		raw, err := json.Marshal(reply)
		if err != nil {
			return err
		}
		return format.Write(out, output, json.RawMessage(raw))
	}
	if reply.Queued != nil {
		_, err := fmt.Fprintf(out, "Queued action %s (see `forskap queue list`)\n", plain(reply.Queued.Id))
		return err
	}
	return render(out, output, spec, reply.Result)
}

func render(out io.Writer, output format.Format, spec sdk.Command, result json.RawMessage) error {
	if output.IsStructured() {
		return format.Write(out, output, result)
	}
	var data any
	decoder := json.NewDecoder(bytes.NewReader(result))
	decoder.UseNumber()
	if err := decoder.Decode(&data); err != nil {
		return err
	}
	if len(bytes.TrimSpace(result[decoder.InputOffset():])) != 0 {
		return fmt.Errorf("trailing data in command result")
	}
	if len(spec.Widgets) == 0 {
		return format.WriteJSON(out, result)
	}
	view := widgetView{data: data, color: term.Colored(out), width: term.Columns(out, maxWidgetBytes)}
	if err := view.stack(spec.Widgets, 0); err != nil {
		return err
	}
	_, err := view.text.WriteTo(out)
	return err
}

const maxWidgetBytes = 8 << 20

type widgetView struct {
	data                    any
	text                    bytes.Buffer
	color                   bool
	width, cells, templates int
}

func (v *widgetView) line(text string) error {
	if v.text.Len()+len(text)+1 > maxWidgetBytes {
		return fmt.Errorf("widget output exceeds 8 MiB")
	}
	v.text.WriteString(text)
	v.text.WriteByte('\n')
	return nil
}

func (v *widgetView) stack(widgets []sdk.Widget, depth int) error {
	if depth > 16 {
		return fmt.Errorf("widgets nested too deeply")
	}
	for _, widget := range widgets {
		label, err := v.label(widget.Label)
		if err != nil {
			return err
		}
		value, _ := widgetField(v.data, widget.Field)
		switch widget.Kind {
		case "message", "summary", "section":
			if widget.Field != "" {
				cell, err := widgetCell(value, widget.Format)
				if err != nil {
					return err
				}
				if label != "" {
					label += ": "
				}
				label += cell
			}
			if label != "" || widget.Kind != "section" {
				if err := v.line(label); err != nil {
					return err
				}
			}
			if widget.Kind == "section" {
				if err := v.stack(widget.Children, depth+1); err != nil {
					return err
				}
			}
		case "table", "details":
			if label != "" {
				if err := v.line(label); err != nil {
					return err
				}
			}
			if err := v.columns(widget, value); err != nil {
				return err
			}
		default:
			return fmt.Errorf("unknown widget kind %q", widget.Kind)
		}
	}
	return nil
}

func (v *widgetView) detail(label string, value any, style string) error {
	cell, err := widgetCell(value, style)
	if err != nil {
		return err
	}
	sep := ": "
	if term.VisibleWidth(label)+2+term.VisibleWidth(cell) > v.width {
		sep = ":\n"
	}
	return v.line(label + sep + cell)
}

func (v *widgetView) columns(widget sdk.Widget, value any) error {
	cols := widget.Columns
	if widget.Kind == "details" && len(cols) == 0 {
		record, ok := value.(map[string]any)
		if !ok {
			return fmt.Errorf("details need a record")
		}
		for _, name := range slices.Sorted(maps.Keys(record)) {
			if err := v.detail(plain(name), record[name], ""); err != nil {
				return err
			}
		}
		return nil
	}
	if len(cols) == 0 || len(cols) > 64 {
		return fmt.Errorf("expected 1 to 64 columns")
	}
	labels := make([]string, len(cols))
	align := make([]table.Align, len(cols))
	for i, col := range cols {
		if len(col.Field) > 256 {
			return fmt.Errorf("column field too long")
		}
		labels[i] = plain(col.Field)
		if col.Label != "" {
			label, err := v.label(col.Label)
			if err != nil {
				return err
			}
			labels[i] = label
		}
		if col.Format == "duration" || col.Format == "signed_duration" {
			align[i] = table.AlignRight
		}
	}
	details := func(row any) error {
		for i, col := range cols {
			field, _ := widgetField(row, col.Field)
			if err := v.detail(labels[i], field, col.Format); err != nil {
				return err
			}
		}
		return nil
	}
	if widget.Kind == "details" {
		return details(value)
	}
	rows, ok := value.([]any)
	if !ok {
		return fmt.Errorf("table needs a list")
	}
	if len(rows) == 0 {
		return v.line("(no rows)")
	}
	v.cells += len(cols) * len(rows)
	if v.cells > 100_000 {
		return fmt.Errorf("too many table cells")
	}
	t := table.New(&v.text, labels, table.WithAlignment(align...), table.WithColor(v.color))
	size := 0
	cells := make([]string, len(cols))
	for _, row := range rows {
		for i, col := range cols {
			field, _ := widgetField(row, col.Field)
			cell, err := widgetCell(field, col.Format)
			if err != nil {
				return err
			}
			size += len(cell)
			if size > maxWidgetBytes {
				return fmt.Errorf("table exceeds 8 MiB")
			}
			cells[i] = cell
		}
		t.Append(cells...)
	}
	width := t.TotalWidth()
	if width > v.width {
		for i, row := range rows {
			if i != 0 {
				if err := v.line(""); err != nil {
					return err
				}
			}
			if err := details(row); err != nil {
				return err
			}
		}
		return nil
	}
	if width > maxWidgetBytes/(len(rows)+1) {
		return fmt.Errorf("padded table exceeds 8 MiB")
	}
	if err := t.Render(); err != nil {
		return err
	}
	if v.text.Len() > maxWidgetBytes {
		return fmt.Errorf("widget output exceeds 8 MiB")
	}
	return nil
}

func widgetField(value any, path string) (any, bool) {
	if path != "" {
		for key := range strings.SplitSeq(path, ".") {
			record, _ := value.(map[string]any)
			var ok bool
			if value, ok = record[key]; !ok {
				return nil, false
			}
		}
	}
	return value, true
}

var labelExpression = regexp.MustCompile(`^\s*([a-zA-Z_]\w*(?:\.[a-zA-Z_]\w*)*)\s*(?:\|\s*(count|unescaped)\s*)?$`)

func (v *widgetView) label(source string) (string, error) {
	const limit = 4096
	if len(source) > limit {
		return "", fmt.Errorf("widget label too long")
	}
	if !strings.Contains(source, "{") {
		return plain(source), nil
	}
	v.templates++
	if v.templates > 64 || strings.HasSuffix(source, "\\") {
		return "", fmt.Errorf("invalid or excessive widget templates")
	}
	var out strings.Builder
	for {
		prefix, rest, found := strings.Cut(source, "{")
		out.WriteString(prefix)
		if !found {
			break
		}
		expr, suffix, closed := strings.Cut(rest, "}")
		match := labelExpression.FindStringSubmatch(expr)
		if !closed || match == nil {
			return "", fmt.Errorf("invalid widget placeholder %q", expr)
		}
		value, ok := widgetField(v.data, match[1])
		if !ok {
			return "", fmt.Errorf("unknown widget field %q", match[1])
		}
		if match[2] == "count" {
			items, ok := value.([]any)
			if !ok {
				return "", fmt.Errorf("count needs a list")
			}
			value = len(items)
		}
		switch value.(type) {
		case nil:
		case map[string]any, []any:
			return "", fmt.Errorf("widget labels require scalar fields")
		default:
			fmt.Fprint(&out, value)
		}
		if out.Len() > limit {
			return "", fmt.Errorf("widget label too long")
		}
		source = suffix
	}
	if out.Len() > limit {
		return "", fmt.Errorf("widget label too long")
	}
	return plain(out.String()), nil
}

func plain(s string) string {
	return strings.Map(func(r rune) rune {
		if unicode.IsControl(r) {
			return ' '
		}
		return r
	}, s)
}

func widgetCell(value any, style string) (string, error) {
	if value == nil {
		return "?", nil
	}
	if n, ok := value.(json.Number); ok && (style == "duration" || style == "signed_duration") {
		if nanos, err := n.Int64(); err == nil {
			minutes := nanos / int64(time.Minute)
			sign := ""
			if nanos < 0 {
				sign, minutes = "-", -minutes
			} else if style == "signed_duration" {
				sign = "+"
			}
			return fmt.Sprintf("%s%02d:%02d", sign, minutes/60, minutes%60), nil
		}
	}
	text, ok := value.(string)
	if !ok {
		raw, err := json.Marshal(value)
		if err != nil {
			return "", err
		}
		text = string(raw)
	} else if style == "date" {
		if t, err := time.Parse(time.RFC3339, text); err == nil {
			text = t.Format(time.DateOnly)
		}
	}
	if len(text) > 16<<10 {
		return "", fmt.Errorf("widget field too long")
	}
	return plain(text), nil
}
