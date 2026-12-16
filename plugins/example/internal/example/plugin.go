package example

import (
	"net/http"

	forskap "github.com/BjarneSeger/forskap/sdk/go"
)

type item struct {
	Name   string `json:"name"`
	State  string `json:"state"`
	Points int64  `json:"points"`
}

type data struct {
	Items []item `json:"items"`
}

func fetch(forskap.FetchInput) (forskap.FetchResult[data], error) {
	return forskap.FetchResult[data]{Resources: data{Items: []item{
		{"alpha", "open", 2},
		{"beta", "closed", 5},
		{"gamma", "open", 8},
		{"delta", "open", 3},
		{"epsilon", "open", 1},
	}}}, nil
}

type totals struct {
	Count  int   `json:"count"`
	Points int64 `json:"points"`
}

func stats(in forskap.QueryInput[struct{}, data]) (totals, error) {
	result := totals{Count: len(in.Data.Items)}
	for _, item := range in.Data.Items {
		result.Points += item.Points
	}
	return result, nil
}

func New(http.RoundTripper) *forskap.Plugin {
	columns := []forskap.Column{
		{Label: "Name", Field: "name"},
		{Label: "State", Field: "state", Format: "state"},
		{Label: "Points", Field: "points"},
	}
	state := "open"
	p := forskap.New(forskap.Manifest{
		Name: "example", Version: "0.1.0", About: "Explore a sample backlog",
		Commands: []forskap.Command{
			{
				Path: []string{"list"}, About: "List the top two items worth at least two points",
				Arguments: []forskap.Argument{{
					Name: "state", Long: "state", Value: "STATE", Help: "Filter by state",
					Default: &state, Suggestions: []string{"open", "closed"},
				}},
				Inputs: []forskap.Input{{
					Name: "items", Resource: "items", OrderBy: "points", Descending: true, Limit: 2,
					Filters: []forskap.Filter{
						{Field: "state", Op: "eq", Value: "$args.state"},
						{Field: "points", Op: "ge", Value: 2},
					},
				}},
				Widgets: []forskap.Widget{{Kind: "table", Field: "items", Columns: columns}},
			},
			{
				Path: []string{"get", "item"}, About: "Show one item",
				Arguments: []forskap.Argument{{
					Name: "name", Value: "NAME", Help: "Item name", Required: true, Completion: "items.name",
				}},
				Inputs: []forskap.Input{{
					Name: "item", Resource: "items", Single: true,
					Filters: []forskap.Filter{{Field: "name", Op: "eq", Value: "$args.name"}},
				}},
				Widgets: []forskap.Widget{{Kind: "details", Field: "item", Columns: columns}},
			},
		},
	})
	forskap.RegisterResource[item](p, forskap.Resource{
		Name: "items", Version: 1, Keys: []string{"name"}, Search: []string{"name"},
	})
	forskap.RegisterFetch(p, forskap.Job{
		Name: "items", IntervalSecs: 300, StaleAfterSecs: 900,
		Outputs: []forskap.Output{{Resource: "items", Mode: "replace"}},
	}, fetch)
	forskap.RegisterQuery(p, forskap.Command{
		Path: []string{"stats"}, About: "Sum points across all items", Handler: "stats",
		Inputs:  []forskap.Input{{Name: "items", Resource: "items"}},
		Widgets: []forskap.Widget{{Kind: "summary", Label: "{count} items worth {points} points"}},
	}, stats)
	return p
}
