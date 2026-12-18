# dendro-aef (AEF)

`dendro-aef` is the **AEF** layer of the dendro IR workspace: application
enhancement framework IR/spec contracts kept separate from the database IR
in `dendro-ir`.

## Boundary

- `dendro-ir` owns database IR types: SQL/SSA model, ops/types, physical
  metadata (`meta`), execution/planning/runtime contracts, wire protocol,
  observability facts and database-IR Allium specs.
- `dendro-aef` depends on `dendro-ir` and owns application-layer contracts:
  `semantic` (Entity/Aggregate/View/Extension/Binding/Policy/Type and
  snapshots), `semantic_index`, `search`, `api_projection`,
  `query_governance`, `import_export_job`, and `RewriteContext` (extending
  physical metadata/observability with optional AEF semantic/search/scope/
  access/governance state).
- The dependency direction is one-way: `dendro-aef -> dendro-ir`; the
  database IR never references AEF contracts.

## Specs and docs

- `spec/semantic.allium` — AEF compiled semantic layer contract.
- `spec/api-projection.allium` — neutral API/UI metadata projection contract.
- `spec/query-governance.allium` — keyset pagination and query governance.
- `spec/aef-context.allium` — AEF rewrite context contract.
- `docs/DESIGN-semantic-layer.md`, `docs/DESIGN-query-governance.md`.

```sh
cd dendro-ir
cargo test --workspace
allium check aef/spec/semantic.allium
allium analyse aef/spec/semantic.allium
```
