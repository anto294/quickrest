# Engine

`quickrest-engine` is restic with rclone built in: one Go binary, built from pinned sources, that the QuickRest core runs as a child process.

- `quickrest-engine restic …` runs restic.
- `quickrest-engine rclone …` runs rclone (only the commands QuickRest uses). With `QR_ARGS_STDIN=1` it also takes arguments from stdin, each ended by a NUL byte, so a secret never shows in the command line other users can read.
- `quickrest-engine scan [filters] -- <folders>` counts what a backup of the folders would hold, for a plan's dry run: the filter options of `restic backup` (`--exclude`, `--iexclude`, `--exclude-caches`, `--one-file-system`, `--exclude-larger-than`) and restic's own scanner, with no repository and no file read. `--apart NAME=PATTERN` leaves nothing out: it also tells how much of the folder the patterns of a name match (`apart`), for each combination of the names given (eight at most, and no pattern that takes others back with `!`). With `--one-file-system` each folder of which nothing is taken, since it is on another disk, is told too (`other_disk`). One JSON line for each folder (`path`, `files`, `dirs`, `others`, `bytes`), for each of the first items that cannot be read (`item`, `error`), and a last one with their number (`errors`).
- restic reaches rclone backends through the same binary (`-o rclone.program="<engine> rclone"`), never an rclone on the `PATH`.

| File | Content |
|---|---|
| `versions` | restic, rclone and Go versions; hash of restic's source archive |
| `quickrest.go` | Added to restic's command at build time: picks restic, rclone or the scan of a dry run |
| `patches/` | Corrections that restic has made since the release in `versions`, until the next one has them |
| `go.mod`, `go.sum` | restic's module with rclone added: every Go module pinned by hash |
| `build.sh` | Builds `target/engine/quickrest-engine` |

```bash
engine/build.sh          # build (Go, curl, bash)
engine/build.sh update   # after a change of versions: remake go.mod and go.sum, then review them
engine/build.sh test     # the tests that come with the corrections of restic
```

restic is built as its release has it, but for the **corrections in `patches/`**: each was merged by restic after that release, concerns data that would be lost or wrong without a word, and has its test with it. The head of each file says what it is and where it comes from. The build puts them in and ends when one does not fit, as when a new release has it: take the file out then. Nothing that restic has not merged goes there ([why](../docs/internals/decisions.md#corrections-of-restic-before-its-next-release)).

The build is reproducible: no paths, no build id, no cgo, the pinned Go toolchain (`GOTOOLCHAIN`). restic is under the BSD 2-Clause license, rclone under the MIT license; `packaging/licenses.py` collects their texts, and those of every Go module in the engine, for the releases.
