# Changelog

All notable changes are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

First public commit, under heavy development: not tested against real restic repositories yet, not for production use.

### Added

- Core (root, Unix socket only) and gateway (unprivileged, HTTPS, login) from one Rust binary.
- Repositories, rclone remotes and backup plans configured from the web UI, with a green dot for what was tested.
- Global encryption key with an optional key per repository, and key rotation.
- Scheduler, retention, hooks, checks, notifications, health check pings and Prometheus metrics.
- Snapshot browsing, single file download, restore into a new folder, forget.
- Operation history with live logs and cancellation.
- English web UI.
