package main

import (
	"fmt"
	"os"

	"github.com/BjarneSeger/forskap/plugins/example/internal/example"
	"github.com/BjarneSeger/forskap/sdk/go/standalone"
)

func main() {
	if err := standalone.Run(example.New, standalone.WithArtifact(artifact)); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
