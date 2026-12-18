# mini-container

A lightweight Linux container runtime written in Rust. It uses Linux namespaces to isolate processes, OverlayFS to keep filesystem changes temporary, and cgroup v2 to limit resource usage.

## Usage

```text
mini-container run --base <DIR> [--layers <DIR>]... [--hostname <NAME>] [-- <CMD> [ARGS...]]
```

| Option | Description | Default |
| --- | --- | --- |
| `-b`, `--base <DIR>` | Base root filesystem (rootfs) directory for the container | Required |
| `-l`, `--layers <DIR>` | Additional directory to overlay on the rootfs. Repeat this option to add multiple layers. | None |
| `--hostname <NAME>` | Hostname inside the container | `mini-container` |
| `-- <CMD> [ARGS...]` | Command and arguments to run inside the container | `/bin/sh` |
