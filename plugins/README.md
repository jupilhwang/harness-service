# openkb connector plugins

External connector plugins follow the NDJSON protocol documented in the root
[README](../README.md#resources-documents-crawling-and-remote-dbs).

## `file://` plugin

`openkb-connector-file` ingests a local file or directory from a `file://` URI
through the external plugin interface.

```bash
chmod +x plugins/openkb-connector-file
export OPENKB_CONNECTOR_DIR="$PWD/plugins"

openkb add file:///Users/me/Notes --to resources/notes --watch-interval 60
# or explicitly:
openkb add --connector file file:///Users/me/Notes --to resources/notes
```

- Text files are emitted as UTF-8 `content`; binary files use `content_base64`.
- Directories recurse deterministically, skipping `.git`, symlinks, and
  `--exclude` names.
- `state.paths` stores the last emitted file list, so removed files produce
  `delete` events on refresh.
