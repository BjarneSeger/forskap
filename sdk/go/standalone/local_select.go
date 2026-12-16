package standalone

import (
	"cmp"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"time"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

func localValid(value any, ty string) bool {
	_, ok := localTyped(value, ty)
	return ok
}

// Convert only for comparison. Preserve the original wire values in the result.
func localTyped(v any, ty string) (any, bool) {
	if v == nil && strings.HasSuffix(ty, "?") {
		return nil, true
	}
	n, _ := v.(json.Number)
	s, isString := v.(string)
	switch strings.TrimSuffix(ty, "?") {
	case "string":
		return s, isString
	case "bool":
		_, ok := v.(bool)
		return v, ok
	case "int64", "duration":
		i, err := n.Int64()
		return i, err == nil
	case "uint64":
		u, err := strconv.ParseUint(n.String(), 10, 64)
		return u, err == nil
	case "float64":
		f, err := n.Float64()
		return f, err == nil
	case "date":
		_, err := time.Parse(time.DateOnly, s)
		return s, err == nil
	case "timestamp":
		t, err := time.Parse(time.RFC3339, s)
		return t.UTC(), err == nil
	case "record":
		_, ok := v.(map[string]any)
		return v, ok
	case "list":
		_, ok := v.([]any)
		return v, ok
	case "json":
		return v, true
	}
	return nil, false
}

func localOrdered(ty string) bool {
	switch strings.TrimSuffix(ty, "?") {
	case "", "record", "list", "json":
		return false
	}
	return true
}

func localCompare(a, b any) int {
	if a == nil && b == nil {
		return 0
	}
	if a == nil {
		return -1
	}
	if b == nil {
		return 1
	}
	switch x := a.(type) {
	case int64:
		return cmp.Compare(x, b.(int64))
	case uint64:
		return cmp.Compare(x, b.(uint64))
	case float64:
		return cmp.Compare(x, b.(float64))
	case time.Time:
		return x.Compare(b.(time.Time))
	case string:
		return cmp.Compare(x, b.(string))
	case bool:
		if a == b {
			return 0
		}
		if x {
			return 1
		}
		return -1
	}
	panic("unordered field")
}

func localOperand(f sdk.Filter, ty string, args map[string]any) (any, error) {
	v := f.Value
	if ref, ok := v.(string); ok && strings.HasPrefix(ref, "$args.") {
		name := strings.TrimPrefix(ref, "$args.")
		var found bool
		v, found = args[name]
		if !found {
			return nil, fmt.Errorf("missing argument %s", name)
		}
		if s, ok := v.(string); ok {
			switch strings.TrimSuffix(ty, "?") {
			case "int64", "uint64", "duration", "float64", "bool":
				v = json.RawMessage(s)
			}
			if f.Op == "in" {
				v = json.RawMessage(s)
			}
		}
	}
	// Manifest literals may still be native Go integers or typed slices.
	var value any
	if localConvert(v, &value) != nil {
		return nil, fmt.Errorf("invalid operand for %s", f.Field)
	}
	return value, nil
}

func localFilter(rows []localRow, f sdk.Filter, ty string, args map[string]any) ([]localRow, error) {
	value, err := localOperand(f, ty, args)
	if err != nil {
		return nil, err
	}
	set := []any{value}
	switch f.Op {
	case "in":
		var ok bool
		if set, ok = value.([]any); !ok {
			return nil, errors.New("in expects a list")
		}
	case "eq":
	case "ge", "gt", "le", "lt":
		if !localOrdered(ty) {
			return nil, fmt.Errorf("cannot order %s", f.Field)
		}
	default:
		return nil, fmt.Errorf("unknown filter %s", f.Op)
	}
	for i, v := range set {
		typed, ok := localTyped(v, ty)
		if !ok {
			return nil, fmt.Errorf("invalid filter for %s", f.Field)
		}
		set[i] = typed
	}
	return slices.DeleteFunc(rows, func(row localRow) bool {
		v, _ := localTyped(row[f.Field], ty)
		if f.Op == "eq" || f.Op == "in" {
			return !slices.ContainsFunc(set, func(x any) bool { return reflect.DeepEqual(v, x) })
		}
		if v == nil || set[0] == nil {
			return true
		}
		order := localCompare(v, set[0])
		switch f.Op {
		case "ge":
			return order < 0
		case "gt":
			return order <= 0
		case "le":
			return order > 0
		default:
			return order >= 0
		}
	}), nil
}

func localSelect(snapshot []localRow, schema sdk.Resource, input sdk.Input, args map[string]any) (any, error) {
	rows := slices.Clone(snapshot)
	for _, f := range input.Filters {
		ty, ok := schema.Fields[f.Field]
		if !ok {
			return nil, fmt.Errorf("unknown filter field %s", f.Field)
		}
		var err error
		rows, err = localFilter(rows, f, ty, args)
		if err != nil {
			return nil, err
		}
	}
	if field := input.OrderBy; field != "" {
		ty := schema.Fields[field]
		if !localOrdered(ty) {
			return nil, fmt.Errorf("cannot order %s", field)
		}
		slices.SortStableFunc(rows, func(a, b localRow) int {
			x, _ := localTyped(a[field], ty)
			y, _ := localTyped(b[field], ty)
			order := localCompare(x, y)
			if input.Descending {
				return -order
			}
			return order
		})
	}
	if input.Limit > 0 && uint64(len(rows)) > uint64(input.Limit) {
		rows = rows[:input.Limit]
	}
	if input.Field != "" && schema.Fields[input.Field] == "" {
		return nil, fmt.Errorf("unknown projection %s", input.Field)
	}
	result := make([]any, len(rows))
	for i, row := range rows {
		result[i] = row
		if input.Field != "" {
			result[i] = row[input.Field]
		}
	}
	if input.Single {
		if len(result) == 0 {
			return nil, nil
		}
		return result[0], nil
	}
	return result, nil
}
