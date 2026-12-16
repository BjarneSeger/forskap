package forskap

import (
	"encoding"
	"encoding/json"
	"fmt"
	"reflect"
	"slices"
	"strings"
	"time"
)

// Date is a calendar date encoded as YYYY-MM-DD.
type Date string

// Fields derives the top-level wire schema of a record. Overrides use JSON
// names and describe fields with custom serialization.
func Fields[T any](overrides map[string]string) (map[string]string, error) {
	t := reflect.TypeFor[T]()
	if t.Kind() != reflect.Struct || customEncoding(t) {
		return nil, fmt.Errorf("%s must be a JSON record struct", t)
	}
	fields := make(map[string]string)
	for i := range t.NumField() {
		f := t.Field(i)
		tag := f.Tag.Get("json")
		if tag == "-" || !f.IsExported() && !f.Anonymous {
			continue
		}
		name, options, _ := strings.Cut(tag, ",")
		if name == "" {
			if f.Anonymous {
				return nil, fmt.Errorf("%s: give embedded field %s an explicit JSON name", t, f.Name)
			}
			name = f.Name
		}
		if _, ok := fields[name]; ok {
			return nil, fmt.Errorf("%s: duplicate JSON field %q", t, name)
		}
		typ := f.Type
		opts := strings.Split(options, ",")
		optional := slices.Contains(opts, "omitempty") || slices.Contains(opts, "omitzero")
		for typ.Kind() == reflect.Pointer {
			optional = true
			typ = typ.Elem()
		}
		kind, ok := overrides[name]
		if !ok {
			kind = fieldType(typ)
			if slices.Contains(opts, "string") {
				switch kind {
				case "bool", "int64", "uint64", "float64", "duration":
					kind = "string"
				}
			}
		}
		switch strings.TrimSuffix(kind, "?") {
		case "string", "int64", "uint64", "float64", "bool", "date", "timestamp", "duration", "record", "list", "json":
		default:
			return nil, fmt.Errorf("%s.%s: unsupported wire type for %s", t, f.Name, typ)
		}
		if optional && !strings.HasSuffix(kind, "?") {
			kind += "?"
		}
		fields[name] = kind
	}
	for name := range overrides {
		if _, ok := fields[name]; !ok {
			return nil, fmt.Errorf("%s: unknown JSON field %q", t, name)
		}
	}
	return fields, nil
}

func customEncoding(t reflect.Type) bool {
	ptr := reflect.PointerTo(t)
	return ptr.Implements(reflect.TypeFor[json.Marshaler]()) ||
		ptr.Implements(reflect.TypeFor[encoding.TextMarshaler]())
}

func fieldType(t reflect.Type) string {
	switch t {
	case reflect.TypeFor[Date]():
		return "date"
	case reflect.TypeFor[time.Time]():
		return "timestamp"
	case reflect.TypeFor[time.Duration]():
		return "duration"
	case reflect.TypeFor[json.RawMessage](), reflect.TypeFor[json.Number](), reflect.TypeFor[any]():
		return "json"
	}
	if customEncoding(t) {
		return ""
	}
	switch t.Kind() {
	case reflect.Bool:
		return "bool"
	case reflect.String:
		return "string"
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		return "int64"
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64:
		return "uint64"
	case reflect.Float32, reflect.Float64:
		return "float64"
	case reflect.Struct:
		return "record"
	case reflect.Map:
		if t.Key().Kind() == reflect.String {
			return "record"
		}
	case reflect.Slice:
		if t.Elem().Kind() == reflect.Uint8 {
			return "string" // base64
		}
		return "list"
	case reflect.Array:
		return "list"
	}
	return ""
}

// Dynamic or custom encoders still need runtime checks.
func checkOutputs[R any](job Job) error {
	t := reflect.TypeFor[R]()
	if t.Kind() != reflect.Struct || customEncoding(t) {
		return nil
	}
	fields, err := Fields[R](nil)
	if err != nil {
		return fmt.Errorf("job %q: %w", job.Name, err)
	}
	for _, output := range job.Outputs {
		if kind := fields[output.Resource]; kind != "list" && kind != "list?" {
			return fmt.Errorf("job %q: %s needs a slice with JSON name %q", job.Name, t, output.Resource)
		}
	}
	return nil
}
