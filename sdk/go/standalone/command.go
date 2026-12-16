package standalone

import (
	"context"
	"fmt"
	"regexp"
	"strconv"
	"strings"

	sdk "github.com/BjarneSeger/forskap/sdk/go"
	"github.com/mittwald/cli-kit/cobrax"
	"github.com/mittwald/cli-kit/format"
	"github.com/spf13/cobra"
)

var cliIdentifier = regexp.MustCompile(`^[a-zA-Z0-9][a-zA-Z0-9_-]*$`)

func command(m sdk.Manifest, invoke func(context.Context, invocation) (commandReply, error)) (*cobra.Command, error) {
	if !cliIdentifier.MatchString(m.Name) {
		return nil, fmt.Errorf("invalid plugin name %q", m.Name)
	}
	root := &cobra.Command{
		Use: m.Name, Short: plain(m.About), Version: plain(m.Version),
		SilenceUsage: true, SilenceErrors: true,
	}
	var options invocation
	flags := root.PersistentFlags()
	flags.BoolVar(&options.Standalone, "standalone", false, "Contact the service directly")
	flags.BoolVar(&options.RequireDaemon, "require-daemon", false, "Require a linked daemon")
	flags.BoolVar(&options.Offline, "offline", false, "Use cached data or queue an action")
	flags.BoolVar(&options.Refresh, "refresh", false, "Refresh the requested data before execution")
	root.MarkFlagsMutuallyExclusive("standalone", "require-daemon")
	root.MarkFlagsMutuallyExclusive("standalone", "offline")
	root.MarkFlagsMutuallyExclusive("refresh", "offline")
	cobrax.AddColorFlag(root, "Color terminal output")
	var output format.Format
	formats := format.Set{format.Text, format.JSON, format.YAML}
	flags.VarP(format.NewValue(&output, format.Text, formats), "output", "o", "Output format ("+formats.String()+")")
	if err := root.RegisterFlagCompletionFunc("output", cobrax.CompleteValues(formats.Names()...)); err != nil {
		return nil, err
	}

	nodes := map[string]*cobra.Command{}
	for _, spec := range m.Commands {
		cmd := root
		for i, name := range spec.Path {
			if !cliIdentifier.MatchString(name) || name == "help" ||
				i == 0 && (name == "completion" || name == "auth" || name == "integration") {
				return nil, fmt.Errorf("invalid or reserved command %q", name)
			}
			if cmd.Runnable() {
				return nil, fmt.Errorf("command %q cannot be a group", cmd.CommandPath())
			}
			key := strings.Join(spec.Path[:i+1], " ")
			if nodes[key] == nil {
				nodes[key] = &cobra.Command{Use: name}
				cmd.AddCommand(nodes[key])
			}
			cmd = nodes[key]
		}
		if cmd == root || cmd.Runnable() || cmd.HasSubCommands() {
			return nil, fmt.Errorf("empty or conflicting command path %q", spec.Path)
		}
		cmd.Short = plain(spec.About)
		if err := addArguments(cmd, spec.Arguments); err != nil {
			return nil, fmt.Errorf("%s: %w", cmd.CommandPath(), err)
		}
		cmd.RunE = func(c *cobra.Command, args []string) error {
			in := options
			in.Command, in.Output = spec, output.String()
			if in.Offline && spec.Action != nil && !spec.Action.Queue {
				return fmt.Errorf("action cannot be queued with --offline")
			}
			if len(spec.Inputs) == 0 && (in.Refresh || in.Offline && spec.Action == nil) {
				return fmt.Errorf("command has no cached inputs")
			}
			values, err := argumentValues(c, spec.Arguments, args)
			if err != nil {
				return err
			}
			in.Args = values
			reply, err := invoke(c.Context(), in)
			for _, warning := range reply.Warnings {
				_, _ = fmt.Fprintln(c.ErrOrStderr(), "warning:", plain(warning))
			}
			if err != nil {
				return err
			}
			return render(c.OutOrStdout(), output, spec, reply.Result)
		}
	}
	// Cobra otherwise treats an unknown nested command as a request for help.
	for _, cmd := range nodes {
		if cmd.HasSubCommands() {
			cmd.Args = cobra.NoArgs
			cmd.RunE = func(c *cobra.Command, _ []string) error { return c.Help() }
		}
	}
	cobrax.NoFileCompletions(root)
	cobrax.NoFileArgs(root)
	return root, nil
}

func argumentName(name string) bool {
	switch name {
	case "help", "version", "color", "output", "offline", "refresh", "standalone", "require-daemon":
		return false
	}
	return cliIdentifier.MatchString(name)
}

// Show the manifest's value name in flag help.
type stringOption struct {
	name, value string
}

func (o *stringOption) Type() string   { return o.name }
func (o *stringOption) String() string { return o.value }
func (o *stringOption) Set(s string) error {
	o.value = s
	return nil
}

func addArguments(cmd *cobra.Command, args []sdk.Argument) error {
	names, longs := map[string]bool{}, map[string]bool{}
	var positional []sdk.Argument
	required := 0
	for _, a := range args {
		if !argumentName(a.Name) || names[a.Name] {
			return fmt.Errorf("invalid, reserved or duplicate argument %q", a.Name)
		}
		names[a.Name] = true
		help, value := plain(a.Help), plain(a.Value)
		def := ""
		if a.Default != nil {
			def = *a.Default
		}
		if a.Long == "" {
			if value == "" || a.Required && required < len(positional) {
				return fmt.Errorf("invalid positional argument %q", a.Name)
			}
			if a.Required {
				required++
				cmd.Use += " " + value
			} else {
				cmd.Use += " [" + value + "]"
			}
			if len(positional) == 0 {
				cmd.Long = cmd.Short + "\n\nArguments:"
			}
			cmd.Long += "\n  " + value + "  " + help
			if a.Default != nil {
				cmd.Long += fmt.Sprintf(" (default %q)", def)
			}
			positional = append(positional, a)
			continue
		}
		if !argumentName(a.Long) || longs[a.Long] {
			return fmt.Errorf("invalid, reserved or duplicate option --%s", a.Long)
		}
		longs[a.Long] = true
		if value == "" {
			var initial bool
			if a.Default != nil {
				var err error
				if initial, err = strconv.ParseBool(def); err != nil {
					return fmt.Errorf("invalid boolean default for --%s", a.Long)
				}
			}
			cmd.Flags().Bool(a.Long, initial, help)
		} else {
			cmd.Flags().Var(&stringOption{name: value, value: def}, a.Long, help)
			cmd.Flags().Lookup(a.Long).DefValue = plain(def)
			if err := cmd.RegisterFlagCompletionFunc(a.Long, func(_ *cobra.Command, _ []string, typed string) ([]string, cobra.ShellCompDirective) {
				return cobrax.CompletePrefix(a.Suggestions, typed)
			}); err != nil {
				return err
			}
		}
		if a.Required {
			if err := cmd.MarkFlagRequired(a.Long); err != nil {
				return err
			}
		}
	}
	for _, a := range args {
		if a.Conflicts != "" && (a.Name == a.Conflicts || !names[a.Conflicts]) {
			return fmt.Errorf("invalid conflict for %q", a.Name)
		}
	}
	cmd.Args = cobra.RangeArgs(required, len(positional))
	cmd.ValidArgsFunction = func(_ *cobra.Command, args []string, typed string) ([]string, cobra.ShellCompDirective) {
		if len(args) < len(positional) {
			return cobrax.CompletePrefix(positional[len(args)].Suggestions, typed)
		}
		return nil, cobra.ShellCompDirectiveNoFileComp
	}
	return nil
}

func argumentValues(cmd *cobra.Command, specs []sdk.Argument, args []string) (map[string]any, error) {
	values := map[string]any{}
	for _, a := range specs {
		switch {
		case a.Long == "":
			if len(args) > 0 {
				values[a.Name], args = args[0], args[1:]
			} else if a.Default != nil {
				values[a.Name] = *a.Default
			}
		case a.Value == "":
			values[a.Name], _ = cmd.Flags().GetBool(a.Long)
		case cmd.Flags().Changed(a.Long) || a.Default != nil:
			values[a.Name] = cmd.Flags().Lookup(a.Long).Value.String()
		}
	}
	// The daemon checks conflicts after applying defaults, including positionals.
	set := func(name string) bool { return values[name] != nil && values[name] != false }
	for _, a := range specs {
		if a.Conflicts != "" && set(a.Name) && set(a.Conflicts) {
			return nil, fmt.Errorf("%s conflicts with %s", a.Name, a.Conflicts)
		}
	}
	return values, nil
}
