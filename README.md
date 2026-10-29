# duckdb-sourcemap

JavaScript **Source Map v3** decoding and minified-position resolution, in SQL.
Turn a bundled/minified bundle's `.map` file into a queryable table of
generated→source positions, so "this stack trace frame points at source line N
of file X, function Y" is a single `SELECT`.

Built as a DuckDB **loadable extension** (C extension API, `quack-rs` binding
layer). All the hard work — Base64-VLQ decoding, the `mappings` grammar,
*index* maps (`sections`), and inline vs. `sourcesContent` — is delegated to the
Mozilla [`sourcemap`](https://crates.io/crates/sourcemap) crate (BSD-3). This
extension only projects its results into DuckDB rows and structs.

Migrated from [Query-farm/vgi-sourcemap](https://github.com/Query-farm/vgi-sourcemap).

## Functions

The `map` argument of every function is a **VARCHAR** that is either a
filesystem path to a `.map` file **or** an inline Source Map v3 JSON document
(decided by a `looks_like_json` heuristic — a `{` / `[` that isn't a known
prefix is treated as inline JSON).

| Function | Returns | Description |
|---|---|---|
| `lookup(map, gen_line, gen_col)` | `STRUCT(source VARCHAR, src_line BIGINT, src_col BIGINT, name VARCHAR)` | Resolve one generated (minified) position to its original source location + symbol name. Out-of-range positions clamp to the nearest mapping; `NULL` map → `NULL`. |
| `source_content(map, src_id)` | `VARCHAR` | The original source text for the `src_id`-th source (from `sourcesContent`); `NULL` if not embedded or `src_id` out of range. |
| `tokens(map)` | table: `gen_line, gen_col, src_id, src_line, src_col, name` | Every mapping segment, one row each (the full decode of `mappings`). |
| `sources(map)` | table: `src_id, source, has_content` | One row per original source. |
| `meta(map)` | table: `version, file, source_root, n_sources, n_names, n_mappings` | A single row describing the map. |

> `lookup_all` (the table-in-out variant that resolves a whole table of frames
> at once) is intentionally not ported — it is sugar over the `lookup` scalar,
> which you can call per-row in SQL. BLOB-typed `map` input is likewise deferred;
> pass a path or inline JSON instead.

## Examples

```sql
-- One decoded map, three ways to look at it:
SELECT * FROM meta('/dist/app.min.js.map');
SELECT * FROM sources('/dist/app.min.js.map');
SELECT gen_line, gen_col, source, src_line, src_col, name
       FROM tokens('/dist/app.min.js.map');

-- Resolve a stack-trace frame (generated line/col):
SELECT lookup('/dist/app.min.js.map', 1, 4287) AS r;
-- { 'source': 'src/components/App.tsx', 'src_line': 118, 'src_col': 9, 'name': 'render' }

-- Walk back to the original source text:
SELECT source_content('/dist/app.min.js.map', 0) AS head;

-- Inline maps, no file on disk:
SELECT * FROM meta('{"version":3,"file":"a.js","sources":["a.js"],"mappings":"AAAA"}');

-- Join decoded frames with an error log:
SELECT e.ts, l.r -> 'source' AS file, l.r -> 'src_line' AS line, l.r -> 'name' AS fn
FROM errors e
JOIN LATERAL (SELECT lookup('/dist/app.min.js.map', e.gline, e.gcol) AS r) l
ON true;
```

## Build

```
make            # configures + builds the release library with metadata footer
make test       # builds, stamps, and runs the SQL-level integration suite
```

`make test` runs `tests/integration.rs` — 10 SQL tests that LOAD the built
`.duckdb_extension` into a real (bundled) in-memory DuckDB and exercise every
function against inline v3 maps (simple, index/`sections`, empty, named,
out-of-range, NULL, and malformed-map error cases).

## CI

`.github/workflows/ci.yml` / `release.yml` use `extension-ci-tools` (git
submodule) to build and sign for `linux_amd64`, `linux_arm64`, `osx_arm64`, and
`windows_amd64`.

## License

MIT (extension); engine code adapted from Mozilla `sourcemap` (BSD-3).
