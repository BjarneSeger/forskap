package main

import (
	"github.com/BjarneSeger/forskap/plugins/example/internal/example"
	sdk "github.com/BjarneSeger/forskap/sdk/go"
)

func main() { example.New(sdk.Transport{}).Serve() }
