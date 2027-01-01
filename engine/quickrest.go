// Package main: the quickrest engine, restic with rclone built in.
//
// This file is added to restic's own command (cmd/restic) at build time by build.sh. The
// first argument picks the program: "restic" runs restic, "rclone" runs rclone, "scan"
// counts what a backup would hold, anything else is refused. restic reaches rclone backends by running this same binary as
// "<engine> rclone serve restic --stdio" (its rclone.program option), so nothing is looked
// up on PATH. Only the rclone commands quickrest uses are built in: no self-update, no
// mount, no other server. sync brings a storage's folder into a plan's local copy, and copy
// what changed there and is as large as before; dedupe puts together two folders of a
// repository that have one name, as Google Drive allows.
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
	"path/filepath"
	"strings"
	"time"

	"github.com/restic/restic/internal/archiver"
	"github.com/restic/restic/internal/filter"
	"github.com/restic/restic/internal/fs"
	"github.com/spf13/pflag"

	_ "github.com/rclone/rclone/backend/all"
	rclone "github.com/rclone/rclone/cmd"
	_ "github.com/rclone/rclone/cmd/about"
	_ "github.com/rclone/rclone/cmd/authorize"
	_ "github.com/rclone/rclone/cmd/config"
	_ "github.com/rclone/rclone/cmd/copy"
	_ "github.com/rclone/rclone/cmd/dedupe"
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

// The names of patterns that scan counts apart, at most: each combination of them is told.
const scanApart = 8

// The folders on other disks that scan names, at most.
const scanOthers = 100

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
// --apart NAME=PATTERN (again for each pattern) leaves nothing out: what the patterns of a
// name match is counted, and told apart besides ("apart", see apartCounts), so that who
// thinks of leaving it out knows how much it is.
//
// With --one-file-system what is on another disk is left out, as by a backup, and the folder where it is, a mount
// point or a subvolume of btrfs, is told: {"other_disk": path}, for the first scanOthers of them.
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
	apart := flags.StringArray("apart", nil, "count apart what a pattern matches (NAME=PATTERN)")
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
	names, err := apartNames(*apart, warnf)
	if err != nil {
		fmt.Fprintln(os.Stderr, "quickrest-engine scan:", err)
		return 2
	}
	local := fs.NewLocal()
	out := json.NewEncoder(os.Stdout)
	stays := opts.ExcludeOtherFS
	opts.ExcludeOtherFS = false
	rejects, err := collectRejectFuncs(opts, targets, local, warnf)
	if err == nil && stays {
		var other archiver.RejectFunc
		if other, err = otherDisks(targets, local, out); err == nil {
			rejects = append(rejects, other)
		}
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "quickrest-engine scan:", err)
		return 2
	}
	keep := archiver.CombineRejectByNames(byName)
	failed := 0
	for _, target := range targets {
		var last archiver.ScanStats
		told := time.Now()
		walk := apartWalk{names: names}
		counts := apartCounts{names: names, of: map[uint]*apartCount{}}
		scanner := archiver.NewScanner(local)
		// Each item is asked for by its name before anything else of it is read.
		scanner.SelectByName = func(item string) bool {
			if !keep(item) {
				return false
			}
			walk.enter(item)
			return true
		}
		scanner.Select = archiver.CombineRejects(rejects)
		scanner.Error = func(item string, err error) error {
			if failed < scanErrors {
				_ = out.Encode(map[string]any{"error": err.Error(), "item": item})
			}
			failed++
			return nil
		}
		scanner.Result = func(_ string, stats archiver.ScanStats) {
			// A file is told right after it was asked for: nothing else came between.
			if stats.Files > last.Files {
				counts.add(walk.now, stats.Bytes-last.Bytes)
			}
			last = stats
			if time.Since(told) >= scanProgress {
				told = time.Now()
				_ = out.Encode(scanCounts(target, stats, counts, true))
			}
		}
		if err := scanner.Scan(context.Background(), []string{target}); err != nil {
			if failed < scanErrors {
				_ = out.Encode(map[string]any{"error": err.Error(), "item": target})
			}
			failed++
			continue
		}
		_ = out.Encode(scanCounts(target, last, counts, false))
	}
	_ = out.Encode(map[string]any{"errors": failed})
	return 0
}

// ---------------------------
//   otherDisks
// ---------------------------
// otherDisks leaves out what is on another disk than the folder it is in, by restic's own rule, and tells of each
// folder of which nothing is taken for that. An empty one is not told: it lacks nothing.
func otherDisks(targets []string, local fs.FS, out *json.Encoder) (archiver.RejectFunc, error) {
	other, err := archiver.RejectByDevice(targets, local)
	if err != nil {
		return nil, err
	}
	told := map[string]bool{}
	return func(item string, fi *fs.ExtendedFileInfo, filesystem fs.FS) bool {
		if !other(item, fi, filesystem) {
			return false
		}
		if folder := filepath.Dir(item); !told[folder] && len(told) < scanOthers {
			told[folder] = true
			_ = out.Encode(map[string]any{"other_disk": folder})
		}
		return true
	}, nil
}

// ---------------------------
//   scanCounts
// ---------------------------
// The counts of a folder as scan writes them: final, or so far (progress).
func scanCounts(path string, stats archiver.ScanStats, apart apartCounts, progress bool) map[string]any {
	counts := map[string]any{"path": path, "files": stats.Files, "dirs": stats.Dirs, "others": stats.Others, "bytes": stats.Bytes}
	if len(apart.names) > 0 {
		counts["apart"] = apart.lines()
	}
	if progress {
		counts["progress"] = true
	}
	return counts
}

// ---------------------------
//   apartName
// ---------------------------
// apartName is a name of --apart with its patterns, which match what those of --exclude do.
type apartName struct {
	name string
	// Whether one of them matches an item, or a folder above it, as restic says.
	whole filter.RejectByNameFunc
	// The same for an item in a folder that none matches, where most of them (**/node_modules,
	// *.tmp) need only the end of its path: the ends, in parts, and whether another matches.
	ends  [][]string
	other filter.RejectByNameFunc
}

// matches tells whether a pattern of the name matches item. in: it is in a folder the scanner
// went by, which none of them matches.
func (n *apartName) matches(item string, in bool) bool {
	if !in {
		return n.whole(item)
	}
	for _, parts := range n.ends {
		if endsWith(item, parts) {
			return true
		}
	}
	return n.other(item)
}

// endsWith tells whether the last parts of an item's path match these, each a pattern.
func endsWith(item string, parts []string) bool {
	for i := len(parts) - 1; i >= 0; i-- {
		cut := strings.LastIndexByte(item, os.PathSeparator)
		if cut < 0 {
			return false
		}
		if ok, err := filepath.Match(parts[i], item[cut+1:]); err != nil || !ok {
			return false
		}
		item = item[:cut]
	}
	return true
}

// ---------------------------
//   apartNames
// ---------------------------
// The names of --apart, in the order given.
func apartNames(args []string, warnf func(msg string, values ...any)) ([]apartName, error) {
	var order []string
	patterns := map[string][]string{}
	for _, arg := range args {
		name, pattern, both := strings.Cut(arg, "=")
		if !both || name == "" || pattern == "" {
			return nil, fmt.Errorf("--apart takes NAME=PATTERN, not %q", arg)
		}
		// One that takes back what others match (!) says something only among all of them.
		if strings.HasPrefix(pattern, "!") {
			return nil, fmt.Errorf("--apart takes no pattern that takes others back: %q", arg)
		}
		if _, known := patterns[name]; !known {
			order = append(order, name)
		}
		patterns[name] = append(patterns[name], pattern)
	}
	if len(order) > scanApart {
		return nil, fmt.Errorf("--apart takes %d names at most", scanApart)
	}
	names := make([]apartName, 0, len(order))
	for _, name := range order {
		if err := filter.ValidatePatterns(patterns[name]); err != nil {
			return nil, fmt.Errorf("--apart %s: %w", name, err)
		}
		ends, others := endsOf(patterns[name])
		names = append(names, apartName{
			name:  name,
			whole: filter.RejectByPattern(patterns[name], warnf),
			ends:  ends,
			other: filter.RejectByPattern(others, warnf),
		})
	}
	return names, nil
}

// endsOf parts the patterns of a name in those that a path matches where its last parts do,
// at any depth, and the others.
func endsOf(patterns []string) (ends [][]string, others []string) {
	for _, pattern := range patterns {
		end := strings.TrimPrefix(filepath.Clean(pattern), "**/")
		if strings.HasPrefix(end, "/") || strings.Contains(end, "**") {
			others = append(others, pattern)
			continue
		}
		ends = append(ends, strings.Split(end, "/"))
	}
	return ends, others
}

// ---------------------------
//   apartWalk
// ---------------------------
// apartWalk follows the scanner from an item to the next and says which names match each: a bit
// for each name. What matches a folder matches all it holds, as when it is left out.
type apartWalk struct {
	names []apartName
	// The item before this one and the folders above it, the nearest last.
	above []apartItem
	// The names that match the item the scanner is at.
	now uint
}

// apartItem is an item the scanner went by: the start of the path of all it holds, its names.
type apartItem struct {
	inside string
	names  uint
}

// enter goes on to item; the scanner takes a folder, then what is in it.
func (w *apartWalk) enter(item string) {
	for len(w.above) > 0 && !strings.HasPrefix(item, w.above[len(w.above)-1].inside) {
		w.above = w.above[:len(w.above)-1]
	}
	in := len(w.above) > 0
	w.now = 0
	if in {
		w.now = w.above[len(w.above)-1].names
	}
	for i := range w.names {
		if w.now&(1<<i) == 0 && w.names[i].matches(item, in) {
			w.now |= 1 << i
		}
	}
	w.above = append(w.above, apartItem{inside: item + string(os.PathSeparator), names: w.now})
}

// ---------------------------
//   apartCounts
// ---------------------------
// apartCounts holds what the names match in a folder, for each combination of them: a file that
// two names match is in the count of the two together, and in no other. Whoever leaves some of
// the names out knows then what is left, whichever they are.
type apartCounts struct {
	names []apartName
	of    map[uint]*apartCount
}

// apartCount is how many files, and their size.
type apartCount struct {
	files, bytes uint64
}

// add counts a file of size bytes that the names match; nothing when none does.
func (c *apartCounts) add(names uint, size uint64) {
	if names == 0 {
		return
	}
	count := c.of[names]
	if count == nil {
		count = &apartCount{}
		c.of[names] = count
	}
	count.files++
	count.bytes += size
}

// lines writes them: [{"names": [...], "files", "bytes"}], in an order that does not change.
func (c *apartCounts) lines() []map[string]any {
	lines := []map[string]any{}
	for combination := uint(1); combination < 1<<len(c.names); combination++ {
		count := c.of[combination]
		if count == nil {
			continue
		}
		var names []string
		for i, name := range c.names {
			if combination&(1<<i) != 0 {
				names = append(names, name.name)
			}
		}
		lines = append(lines, map[string]any{"names": names, "files": count.files, "bytes": count.bytes})
	}
	return lines
}
