// Dendro IR `duckdb` dialect op definitions (restricted TableGen-like DSL).
//
// Registered by `regen-ops`; capability data lives in
// `capabilities/duckdb-2.0.1.toml`.
//
// Two layers live here:
//   * semantic dialect ops for DuckDB SQL extensions that have a first-class
//     shape in the unified IR (`duckdb.qualify`, `duckdb.pivot`,
//     `duckdb.unpivot`, `duckdb.star`, `duckdb.option`, `duckdb.try_cast`,
//     `duckdb.interval`, `duckdb.list_literal`, `duckdb.struct_literal`,
//     `duckdb.map_literal`, `duckdb.lambda`);
//   * structured syntax-tree nodes (`duckdb.rule`, `duckdb.token`) for
//     DuckDB-specific grammar statements whose semantics are not modeled by
//     std.* yet, plus `duckdb.trivia` for comments/hints anchored by token
//     ordinal.  These nodes store grammar rule names and token payloads, not a
//     raw SQL string; the emitter renders SQL by traversing the node structure.

def Duckdb_Rule : Std_Op<"duckdb.rule", [Pure]> {
  // Generic structured DuckDB grammar node: `rule` is the PEG grammar rule
  // name; children are nested `duckdb.rule` / `duckdb.token` values in source
  // order.  Used as a dialect envelope only for grammar constructs without a
  // dedicated semantic op.
  let arguments = (ins Variadic<Any>:$children, StrAttr:$rule);
  let results = (outs Any:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$children attr-dict `:` type($result)";
}

def Duckdb_Token : Std_Op<"duckdb.token", [Pure]> {
  // Leaf token payload: `kind` is the DuckDB token class (keyword,
  // identifier, number, string, operator, literal, ...), `text` is the token
  // lexeme (no surrounding SQL text is stored).
  let arguments = (ins StrAttr:$kind, StrAttr:$text);
  let results = (outs Any:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Duckdb_Trivia : Std_Op<"duckdb.trivia", [Pure, Hint, Droppable]> {
  // Structured comment/trivia node for DuckDB syntax-tree IR; anchored to the
  // next token ordinal (`before_token`) so internal and trailing comments are
  // position-stable across emit/reparse.
  let arguments = (ins StrAttr:$kind, StrAttr:$text, I64Attr:$before_token);
  let results = (outs Any:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Duckdb_Qualify : Std_Op<"duckdb.qualify", [Pure]> {
  // DuckDB `QUALIFY <pred>` post-aggregation/window filter.
  let arguments = (ins AnyOf<Plan, Rel>:$input, Bool:$pred);
  let results = (outs AnyOf<Plan, Rel>:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input `,` $pred attr-dict `:` type($result)";
}

def Duckdb_Pivot : Std_Op<"duckdb.pivot", [Pure]> {
  // `PIVOT ... ON ... USING ...` / `SELECT * FROM tbl PIVOT (...)`.
  // `spec` carries the structured pivot header (aggregates/for/group-by
  // tokens joined canonically); `exprs` carries expression operands.
  let arguments = (ins AnyOf<Plan, Rel>:$input, Variadic<AnyOf<Scalar, Bool>>:$exprs,
                    StrAttr:$spec);
  let results = (outs AnyOf<Plan, Rel>:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Duckdb_Unpivot : Std_Op<"duckdb.unpivot", [Pure]> {
  let arguments = (ins AnyOf<Plan, Rel>:$input, Variadic<AnyOf<Scalar, Bool>>:$exprs,
                    StrAttr:$spec);
  let results = (outs AnyOf<Plan, Rel>:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Duckdb_Star : Std_Op<"duckdb.star", [Pure]> {
  // Projection star modifier (`* EXCLUDE (...)`, `* REPLACE (...)`,
  // `* RENAME (...)`).  `modifier` is exclude|replace|rename; `names` is a
  // canonical comma-separated list; `exprs` carries replacement expressions.
  let arguments = (ins AnyOf<Plan, Rel>:$input, Variadic<Scalar>:$exprs,
                    StrAttr:$modifier, StrAttr:$names);
  let results = (outs AnyOf<Plan, Rel>:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Duckdb_Option : Std_Op<"duckdb.option", [Pure]> {
  // Dialect/arrangement option wrapper that preserves non-semantic syntax
  // choices in IR (e.g. from_first, group_by_all, order_by_all,
  // limit_percent, fetch_first, offset_before_limit).  Type-preserving
  // wrapper (verifier checks input/result type equality).
  let arguments = (ins Any:$input, StrAttr:$kind, StrAttr:$value);
  let results = (outs Any:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Duckdb_TryCast : Std_Op<"duckdb.try_cast", [Pure]> {
  // DuckDB `TRY_CAST(expr AS type)` (NULL on conversion failure).
  let arguments = (ins Scalar:$input, StrAttr:$target_type);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Duckdb_Interval : Std_Op<"duckdb.interval", [Pure]> {
  // `INTERVAL <value> <unit>` / `INTERVAL '...'`.
  let arguments = (ins StrAttr:$value, StrAttr:$unit);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Duckdb_ListLiteral : Std_Op<"duckdb.list_literal", [Pure]> {
  // `[a, b, ...]` list/array literal.
  let arguments = (ins Variadic<Scalar>:$items);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$items attr-dict `:` type($result)";
}

def Duckdb_StructLiteral : Std_Op<"duckdb.struct_literal", [Pure]> {
  // `{'a': expr, ...}` struct literal.  `fields` is a canonical
  // comma-separated list of field names aligned with `values` operands.
  let arguments = (ins Variadic<Scalar>:$values, StrAttr:$fields);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$values attr-dict `:` type($result)";
}

def Duckdb_MapLiteral : Std_Op<"duckdb.map_literal", [Pure]> {
  // `MAP {'k': v, ...}`; operands are key/value expressions in pairs.
  let arguments = (ins Variadic<Scalar>:$items);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$items attr-dict `:` type($result)";
}

def Duckdb_Lambda : Std_Op<"duckdb.lambda", [Pure]> {
  // Lambda expression: `x -> body` / `(x, y) -> body`; `params` is a
  // canonical comma-separated parameter list, `body` is one operand.
  let arguments = (ins Scalar:$body, StrAttr:$params);
  let results = (outs Scalar:$result);
  let portability = "dialect:duckdb";
  let assemblyFormat = "$body attr-dict `:` type($result)";
}
