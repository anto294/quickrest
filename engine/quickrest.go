// Package main: the quickrest engine, restic with rclone built in.
//
// This file is added to restic's own command (cmd/restic) at build time by build.sh. The
// first argument picks the program: "restic" runs restic, "rclone" runs rclone, anything
// else is refused. restic reaches rclone backends by running this same binary as
// "<engine> rclone serve restic --stdio" (its rclone.program option), so nothing is looked
// up on PATH. Only the rclone commands quickrest uses are built in: no self-update, no
// mount, no other server. sync brings a storage's folder into a plan's local copy.
//
// With QR_ARGS_STDIN=1 in its environment, "rclone" also takes arguments from stdin, each
// ended by a NUL byte: a secret one never shows in the command line other users can read
// (/proc/<pid>/cmdline), such as the login token of a Jottacloud sign-in.
package main

import (
	"fmt"
	"io"
	"os"
	"strings"

	_ "github.com/rclone/rclone/backend/all"
	rclone "github.com/rclone/rclone/cmd"
	_ "github.com/rclone/rclone/cmd/about"
	_ "github.com/rclone/rclone/cmd/authorize"
	_ "github.com/rclone/rclone/cmd/config"
	_ "github.com/rclone/rclone/cmd/lsd"
	_ "github.com/rclone/rclone/cmd/lsjson"
	_ "github.com/rclone/rclone/cmd/mkdir"
	_ "github.com/rclone/rclone/cmd/obscure"
	_ "github.com/rclone/rclone/cmd/serve"
	_ "github.com/rclone/rclone/cmd/serve/restic"
	_ "github.com/rclone/rclone/cmd/size"
	_ "github.com/rclone/rclone/cmd/sync"
	_ "github.com/rclone/rclone/cmd/version"
)

// ---------------------------
//   init
// ---------------------------
// Pick the program from the first argument before restic reads its own arguments.
//
// The file is named so that this runs after every other init of restic's command.
func init() {
	program := ""
	if len(os.Args) > 1 {
		program = os.Args[1]
	}
	switch program {
	case "restic":
		os.Args = append([]string{"restic"}, os.Args[2:]...)
	case "rclone":
		os.Args = append([]string{"rclone"}, os.Args[2:]...)
		if os.Getenv("QR_ARGS_STDIN") == "1" {
			os.Args = append(os.Args, stdinArgs()...)
		}
		rclone.Main()
		os.Exit(0)
	default:
		fmt.Fprintln(os.Stderr, "usage: quickrest-engine restic|rclone [arguments]")
		os.Exit(2)
	}
}

// ---------------------------
//   stdinArgs
// ---------------------------
// The arguments on stdin, each ended by a NUL byte; at most argsLimit bytes in all.
func stdinArgs() []string {
	const argsLimit = 64 * 1024
	data, err := io.ReadAll(io.LimitReader(os.Stdin, argsLimit+1))
	if err != nil || len(data) > argsLimit {
		fmt.Fprintln(os.Stderr, "quickrest-engine: the arguments on stdin are unreadable or too long")
		os.Exit(2)
	}
	var args []string
	for _, arg := range strings.Split(string(data), "\x00") {
		if arg != "" {
			args = append(args, arg)
		}
	}
	return args
}
