Rename a declaration with every reference to it, delete a declaration that nothing uses, or undo such a change, in the local checkout. This is the only tool that writes files: it writes all of them or none. Preview a change with `plan` in `code`.

- `{"change": {"op": "rename", "target": "net::Client::send", "to": "post"}}`
- `{"change": {"op": "delete", "target": "src/net.rs:80:8"}}`
- `{"change": {"op": "undo", "id": "<undo id>"}}`

Returns the changed files, the diff, and an undo id. A refusal writes nothing and returns the reasons and the uncertain sites: read those sites before you set `allow_uncertain`. The call first syncs the checkout. `unsynced_checkout` means that the index did not follow in time: call again when `repo.status()` shows that the sync ended. An undo needs files that did not change after the refactor.
