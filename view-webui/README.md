# view-webui

A read-only web interface for Git repositories indexed by [view-index](../view-index).

## Run

From `view-webui/`, point the server at an existing index and open <http://127.0.0.1:3000>:

```sh
cargo run -- -t /path/to/view.db
```

No configuration file is required. To customize the site, copy [gitview.example.toml](gitview.example.toml) to `./gitview.toml`, or select a file with `-c FILE` or `VIEW_CONFIG` (`-c` wins). On Unix, send SIGHUP after creating or editing the file; a failed reload leaves the active settings unchanged.

## Tests

Run `cargo test --locked` from `view-webui/`. If the shared fixtures are missing, prepare them once with `make -C ../maketmpbin repo`.
