# Engine

`quickrest-engine` is restic with rclone built in: one Go binary, built from pinned sources, that the quickrest core runs as a child process.

- `quickrest-engine restic …` runs restic.
- `quickrest-engine rclone …` runs rclone (only the commands quickrest uses). With `QR_ARGS_STDIN=1` it also takes arguments from stdin, each ended by a NUL byte, so a secret never shows in the command line other users can read.
- restic reaches rclone backends through the same binary (`-o rclone.program="<engine> rclone"`), never an rclone on the `PATH`.

| File | Content |
|---|---|
| `versions` | restic, rclone and Go versions; hash of restic's source archive |
| `quickrest.go` | Added to restic's command at build time: picks restic or rclone |
| `go.mod`, `go.sum` | restic's module with rclone added: every Go module pinned by hash |
| `build.sh` | Builds `target/engine/quickrest-engine` and copies the licenses |

```bash
engine/build.sh          # build (Go, curl, bash)
engine/build.sh update   # after a change of versions: remake go.mod and go.sum, then review them
```

The build is reproducible: no paths, no build id, no cgo, the pinned Go toolchain (`GOTOOLCHAIN`). restic is under the BSD 2-Clause license, rclone under the MIT license; the build copies both texts into `target/engine/licenses/`.
