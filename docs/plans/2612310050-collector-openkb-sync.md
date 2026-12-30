# Connect collector and VFS indexing to scheduler

- baseline_revision: `10a7689`
- Goal: collector refreshes due sources and syncs VFS resource documents into openkb periodically; event memory already flows via engine->OpenKb.
- Changes:
  - harness collector `sync_to_openkb` calls openkb POST `/vfs/sync`.
  - scheduler `maybe_refresh_upnote` uses harness Collector refresh_due, then syncs to openkb.
  - collector ingest/refresh and approved note writeback trigger immediate best-effort sync.
  - openkb adds `/vfs/sync` endpoint that calls sync_vfs_index and refreshes in-memory docs/BM25.
