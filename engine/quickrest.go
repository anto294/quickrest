// Package main: the quickrest engine, restic with rclone built in.
//
// This file is added to restic's own command (cmd/restic) at build time by build.sh. The
// first argument picks the program: "restic" runs restic, "rclone" runs rclone, "scan"
// counts what a backup would hold, anything else is refused. restic reaches rclone backends by running this same binary as
// "<engine> rclone serve restic --stdio" (its rclone.program option), so nothing is looked
// up on PATH. Only the rclone commands quickrest uses are built in: no self-update, no
// mount, no other server. sync brings a storage's folder into a plan's local copy.
//
// With QR_ARGS_STDIN=1 in its environment, "rclone" also takes arguments from stdin, each
// ended by a NUL byte: a secret one never shows in the command line other users can read
// (/proc/<pid>/cmdline), such as the login token of a Jottacloud sign-in.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"strings"
	"time"

	"github.com/restic/restic/internal/archiver"
	"github.com/restic/restic/internal/fs"
	"github.com/spf13/pflag"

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
	case "scan":
		os.Exit(scan(os.Args[2:]))
	default:
		fmt.Fprintln(os.Stderr, "usage: quickrest-engine restic|rclone|scan [arguments]")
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

// The items that cannot be read that scan tells of, at most; the rest are only counted.
const scanErrors = 20

// How often scan says how far it is.
const scanProgress = 300 * time.Millisecond

// ---------------------------
//   scan
// ---------------------------
// What a backup of the folders given would hold, without a repository and without reading
// a file: restic's own scanner, with the filters of "restic backup" read from the same
// options (--exclude, --iexclude, --exclude-caches, --one-file-system,
// --exclude-larger-than), so it counts exactly what the backup would take.
//
// One JSON line for each folder ({"path", "files", "dirs", "others", "bytes"}), one now
// and then while it counts (the same with "progress": true), one for each of the first
// scanErrors items that cannot be read ({"error", "item"}) and a last one with how many
// there were ({"errors"}). The exit code: 0, or 2 for options that make no sense.
func scan(args []string) int {
	var opts BackupOptions
	flags := pflag.NewFlagSet("scan", pflag.ContinueOnError)
	flags.SetOutput(io.Discard)
	opts.AddFlags(flags)
	if err := flags.Parse(args); err != nil {
		fmt.Fprintln(os.Stderr, "quickrest-engine scan:", err)
		return 2
	}
	targets := flags.Args()
	warnf := func(msg string, values ...any) { fmt.Fprintf(os.Stderr, msg+"\n", values...) }
	patterns, err := opts.ExcludePatternOptions.CollectPatterns(warnf)
	if err != nil {
		fmt.Fprintln(os.Stderr, "quickrest-engine scan:", err)
		return 2
	}
	byName := make([]archiver.RejectByNameFunc, 0, len(patterns))
	for _, pattern := range patterns {
		byName = append(byName, archiver.RejectByNameFunc(pattern))
	}
	local := fs.NewLocal()
	rejects, err := collectRejectFuncs(opts, targets, local, warnf)
	if err != nil {
		fmt.Fprintln(os.Stderr, "quickrest-engine scan:", err)
		return 2
	}
	out := json.NewEncoder(os.Stdout)
	failed := 0
	for _, target := range targets {
		var last archiver.ScanStats
		told := time.Now()
		scanner := archiver.NewScanner(local)
		scanner.SelectByName = archiver.CombineRejectByNames(byName)
		scanner.Select = archiver.CombineRejects(rejects)
		scanner.Error = func(item string, err error) error {
			if failed < scanErrors {
				_ = out.Encode(map[string]any{"error": err.Error(), "item": item})
			}
			failed++
			return nil
		}
		scanner.Result = func(_ string, stats archiver.ScanStats) {
			last = stats
			if time.Since(told) >= scanProgress {
				told = time.Now()
				_ = out.Encode(scanCounts(target, stats, true))
			}
		}
		if err := scanner.Scan(context.Background(), []string{target}); err != nil {
			if failed < scanErrors {
				_ = out.Encode(map[string]any{"error": err.Error(), "item": target})
			}
			failed++
			continue
		}
		_ = out.Encode(scanCounts(target, last, false))
	}
	_ = out.Encode(map[string]any{"errors": failed})
	return 0
}

// ---------------------------
//   scanCounts
// ---------------------------
// The counts of a folder as scan writes them: final, or so far (progress).
func scanCounts(path string, stats archiver.ScanStats, progress bool) map[string]any {
	counts := map[string]any{"path": path, "files": stats.Files, "dirs": stats.Dirs, "others": stats.Others, "bytes": stats.Bytes}
	if progress {
		counts["progress"] = true
	}
	return counts
}
