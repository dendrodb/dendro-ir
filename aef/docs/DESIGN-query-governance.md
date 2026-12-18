# Query governance: keyset pagination and safety limits

`dendro-ir::query_governance` is the single contract source for keyset/cursor
pagination and per-query safety governance.  Lowering/parser crates consume
these types; gateway/wire code never parses semantic queries or cursors.

## Keyset/cursor contract

- `SortDirection { asc, desc }` and `KeysetOrderKey { field, direction }`
  describe a deterministic, stable sort order (lowering requires every order
  field to be a non-nullable scalar and requires the target primary key as a
  tie-breaker).
- `KeysetCursorPayload { version, snapshot_id, content_hash, object_id, order,
  filter_fingerprint, scope, values }` binds a cursor to one semantic snapshot,
  target, query scope and normalized filter/search shape.
- `KeysetCursorBinding` carries the request-side expectation and
  `KeysetCursorPayload::validate_binding` fails closed on any mismatch
  (snapshot/content/target/scope/filter/search/order).
- `encode_keyset_cursor` / `decode_keyset_cursor` produce an opaque
  `dck1.<base64url-json>.<checksum>` token; the SHA-256 checksum detects token
  corruption/tampering, and structure validation rejects missing/duplicate
  order keys, value-count mismatches, NULL boundary values and invalid numeric
  literals.  Cursor tokens are not an authorization boundary: lowered queries
  still apply row/field policies, filters and tenant bindings.
- `query_filter_fingerprint(filter, search)` canonicalizes and hashes the
  filter/search text bound into the cursor.

## Query limits, cancellation and streaming

- `QueryLimits { timeout_ms?, max_rows?, max_bytes?, max_page_size? }`:
  every configured limit must be positive (`validate` fails closed otherwise).
- `QueryCancelToken`: cloneable cooperative cancellation flag (`cancel`,
  `is_cancelled`), checked by lowering and by `QueryGovernor`.
- `QueryGovernanceError { kind, limit, observed, message }` with
  `QueryLimitKind { timeout, max_rows, max_bytes, max_page_size, cancelled }`
  and stable diagnostics codes `query_timeout`, `query_max_rows`,
  `query_max_bytes`, `query_max_page_size`, `query_cancelled`.
- `QueryStreamPage { rows, bytes, has_more, next_cursor? }` describes one
  streamed page; `validate` requires `has_more => non-empty next_cursor`.
- `QueryGovernor` is a deterministic reference state machine tracking elapsed
  time (explicit `now_ms`), rows, bytes, pages and page-size checks across
  streamed pages; `QueryStreamSink::on_page` provides the streaming consumer
  contract.
- `QueryGovernanceContract` bundles version `dendro.query-governance/v1`,
  limits, cursor payload, page metadata and fail-closed marker.

Allium: `aef/spec/query-governance.allium`.  Contract tests:
`aef/tests/query_governance.rs`.
