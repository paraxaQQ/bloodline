# bookmarks

Bookmarks are shell-owned links persisted in the data dir. `src/store.rs` is the source of truth for the API, validation, ordering and limits; `Store::flush` is how changes reach disk.

## storage

- file: `bookmarks.json` in the shell data dir, next to `history.json` and `session.json` (see README for how the data dir is chosen).
- writes are atomic: pretty JSON goes to `bookmarks.json.tmp`, then is renamed over `bookmarks.json` through the same `write_json` path history and session use.
- changes are marked dirty and saved by `Store::flush`, which also flushes history. the shell already calls `flush` on page updates and on exit.
- `bookmarks.json` is only written when a bookmark changed since the last flush.

shape:

```json
{
  "version": 1,
  "bookmarks": [
    { "url": "https://example.com/", "title": "Example Domain", "added_ms": 1790000000000 }
  ]
}
```

- `version`: schema version, currently `1`.
- `bookmarks`: array in display order, newest first.
- `url`: page URL. only `http://` and `https://` URLs are stored.
- `title`: page title captured when the bookmark was added or last re-added. may be empty.
- `added_ms`: unix epoch milliseconds of the add or last re-add.

## rules

- eligibility: only URLs starting with `http://` or `https://` can be bookmarked. `about:`, `file:`, `chrome:`, `javascript:` and anything else are ignored.
- toggle: toggling a page that is not bookmarked adds it and returns `true`. toggling a bookmarked page removes it and returns `false`. an ineligible URL returns `false` and leaves the list and dirty flag untouched.
- add: adding an already bookmarked URL does not duplicate it. the title is updated, `added_ms` is refreshed to now, and the entry moves to the front. an ineligible URL returns `false` and changes nothing.
- order: newest first. new and re-added entries go to index 0, so `store.bookmarks[0]` is the most recent one.
- removal: removing a bookmarked URL deletes it and returns `true`. removing an unknown URL returns `false` and changes nothing.
- cap: at most 1000 entries (`MAX_BOOKMARKS` in `src/store.rs`). when an add pushes the list past the cap, the oldest entries at the tail are dropped.
- dirty tracking: add, re-add, remove and toggle only set the dirty flag. nothing is written until `Store::flush`.

## load behavior

- missing file: start empty, no warning.
- unreadable file (I/O error other than not found): print a warning to stderr and start empty.
- corrupt file (invalid JSON): print a warning, rename it to `bookmarks.json.bak` in the same directory (replacing an older backup), and start empty. same policy as corrupt `history.json`.
- valid JSON: read the `bookmarks` array. entries missing a string `url` or `title` are skipped, `added_ms` defaults to `0`, non-http(s) entries are skipped, and the list is truncated to 1000. file order is kept.
- a missing or non-array `bookmarks` value loads as an empty list, matching history loading.

## store api

Defined in `src/store.rs`:

- `pub struct Bookmark { pub url: String, pub title: String, pub added_ms: u64 }` (derives `Clone`, `Debug`, `PartialEq`).
- `pub bookmarks: Vec<Bookmark>` on `Store`, loaded by `Store::open`.
- `pub fn is_bookmarked(&self, url: &str) -> bool`
- `pub fn add_bookmark(&mut self, url: &str, title: &str) -> bool`: `true` when added or updated, `false` when the URL is ineligible.
- `pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool`: `true` when added, `false` when removed or ignored.
- `pub fn remove_bookmark(&mut self, url: &str) -> bool`

## limits

- flat list only: no folders, rename/edit UI, import/export, or sync.
- UI wiring (star toggle, side panel, shortcuts) is separate and calls this API.
