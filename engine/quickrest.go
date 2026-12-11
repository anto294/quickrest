// Package main: the quickrest engine, restic with rclone built in.
//
// This file is added to restic's own command (cmd/restic) at build time by build.sh. The
// first argument picks the program: "restic" runs restic, "rclone" runs rclone, anything
// else is refused. restic reaches rclone backends by running this same binary as
// "<engine> rclone serve restic --stdio" (its rclone.program option), so nothing is looked
// up on PATH. Only the rclone commands quickrest uses are built in: no self-update, no
// mount, no other server.
package main

import (
	"fmt"
	"os"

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
		rclone.Main()
		os.Exit(0)
	default:
		fmt.Fprintln(os.Stderr, "usage: quickrest-engine restic|rclone [arguments]")
		os.Exit(2)
	}
}
