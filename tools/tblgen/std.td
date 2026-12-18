// Dendro std dialect: first semantic SQL IR draft.
//
// This file is a design prototype for the target IR, not the legacy
// !plan/!expr registry.  Every relation value is !rel<...>; every scalar is
// !scalar<SqlType> (the Rust side maps this to Type::Scalar); predicates are
// !bool.  Attributes are structured (see AggSpec/WindowSpec), not dotted keys.

include "base.td"

def Std : Dialect<"std">;

class Std_Op<string mnemonic, list<Trait> traits = []>
    : Op<Std, mnemonic, traits> {
  let portability = "standard";
}

class Std_RelOp<string mnemonic, list<Trait> traits = []>
    : Std_Op<mnemonic, [Pure] # traits> {
  // Transitional: legacy modules still use !plan; new lowering emits !rel.
  let results = (outs AnyOf<[Plan, Rel]>:$result);
}

// ---------------------------------------------------------------------------
// Structured attributes
// ---------------------------------------------------------------------------

def AggSpec : Attr<"agg_spec"> {
  string summary = "one aggregate call: func, distinct, is_star, arg_index";
}

def WindowSpec : Attr<"window_spec"> {
  string summary = "one window call: func, partition_len, order_len, frame";
}

// ---------------------------------------------------------------------------
// Relational core
// ---------------------------------------------------------------------------

def TableSymbol : Std_Op<"table", [Pure, Symbol]> {
  let arguments = (ins StrAttr:$name);
  let results = (outs Table:$result);
}

def Values : Std_RelOp<"values"> {
  // `types` is optional: "i64,i32,bool,text,float,decimal" in column order.
  // The frontend supplies it; the IR never guesses a type from a literal.
  let arguments = (ins ListAttr<StrAttr>:$rows, OptionalAttr<StrAttr>:$types);
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Scan : Std_RelOp<"scan"> {
  // as_of/branch are part of the scan contract: a plan never reads "latest"
  // implicitly, so a cached or replicated plan stays reproducible.
  let arguments = (ins Optional<Table>:$table, StrAttr:$as_of, StrAttr:$branch);
  let assemblyFormat = "$table attr-dict `:` type($result)";
}

def Field : Std_Op<"field", [Pure]> {
  // D2: a field is addressed by stable ColId, never by name or ordinal.
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, ColIdAttr:$col, StrAttr:$name);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$input `,` $col attr-dict `:` type($result)";
}

def Filter : Std_RelOp<"filter"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Bool:$pred);
  let assemblyFormat = "$input `,` $pred attr-dict `:` type($result)";
}

def Project : Std_RelOp<"project"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$exprs,
                    ListAttr<StrAttr>:$names, BoolAttr:$wildcard);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Join : Std_RelOp<"join"> {
  // `kind` is the SQL join type; `algorithm` selects the physical algorithm
  // (hash/merge/nested_loop, default hash).
  let arguments = (ins AnyOf<[Plan, Rel]>:$left, AnyOf<[Plan, Rel]>:$right, Bool:$on,
                    StrAttr:$kind, OptionalAttr<StrAttr>:$algorithm);
  let assemblyFormat = "$left `,` $right `,` $on attr-dict `:` type($result)";
}

def Aggregate : Std_RelOp<"aggregate"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$exprs,
                    I64Attr:$keys_len, ListAttr<AggSpec>:$aggs);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Window : Std_RelOp<"window"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$exprs,
                    ListAttr<WindowSpec>:$calls);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def Distinct : Std_RelOp<"distinct"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Sort : Std_RelOp<"sort"> {
  // `asc` and `nulls_first` are per-key.  Missing nulls_first defaults to the
  // SQL convention: ASC -> NULLS LAST, DESC -> NULLS FIRST.
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$keys,
                    ListAttr<BoolAttr>:$asc, ListAttr<BoolAttr>:$nulls_first);
  let assemblyFormat = "$input `,` $keys attr-dict `:` type($result)";
}

def Limit : Std_RelOp<"limit"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, I64Attr:$limit, I64Attr:$offset);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def SetOp : Std_RelOp<"setop"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$left, AnyOf<[Plan, Rel]>:$right, StrAttr:$kind);
  let assemblyFormat = "$left `,` $right attr-dict `:` type($result)";
}

def Cte : Std_Op<"cte", [Pure, Region]> {
  // The CTE body is a region (one block yielding a relation).  During the
  // !plan -> !rel migration the result accepts either type.
  let arguments = (ins StrAttr:$name);
  let regions = (region AnyRegion:$body);
  let results = (outs AnyOf<[Plan, Rel]>:$result);
}

def Subquery : Std_Op<"subquery", [Pure, Region]> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$outer);
  let regions = (region AnyRegion:$body);
  let results = (outs AnyOf<[Plan, Rel]>:$result);
}

def RecursiveCte : Std_Op<"recursive_cte", [Pure, Region]> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$base, StrAttr:$name);
  let regions = (region AnyRegion:$step);
  let results = (outs AnyOf<[Plan, Rel]>:$result);
}

// ---------------------------------------------------------------------------
// Scalar expressions
// ---------------------------------------------------------------------------

def Literal : Std_Op<"literal", [Pure]> {
  let arguments = (ins StrAttr:$kind, StrAttr:$value);
  let results = (outs Scalar:$result);
  let assemblyFormat = "attr-dict `:` type($result)";
}

def BoolLiteral : Std_Op<"bool_literal", [Pure]> {
  let arguments = (ins BoolAttr:$value);
  let results = (outs Bool:$result);
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Arith : Std_Op<"arith", [Pure]> {
  let arguments = (ins Scalar:$lhs, Scalar:$rhs, StrAttr:$op);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$lhs `,` $rhs attr-dict `:` type($result)";
}

def Compare : Std_Op<"compare", [Pure]> {
  let arguments = (ins Scalar:$lhs, Scalar:$rhs, StrAttr:$op);
  let results = (outs Bool:$result);
  let assemblyFormat = "$lhs `,` $rhs attr-dict `:` type($result)";
}

def Logic : Std_Op<"logic", [Pure]> {
  let arguments = (ins Bool:$lhs, Bool:$rhs, StrAttr:$op);
  let results = (outs Bool:$result);
  let assemblyFormat = "$lhs `,` $rhs attr-dict `:` type($result)";
}

def Not : Std_Op<"not", [Pure]> {
  let arguments = (ins Bool:$input);
  let results = (outs Bool:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Neg : Std_Op<"neg", [Pure]> {
  // Unary minus (`-expr`), kept distinct from binary subtraction so AST/Plan
  // reconstruction is exact.
  let arguments = (ins Scalar:$input);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Pos : Std_Op<"pos", [Pure]> {
  // Unary plus (`+expr`).
  let arguments = (ins Scalar:$input);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Concat : Std_Op<"concat", [Pure]> {
  let arguments = (ins Scalar:$lhs, Scalar:$rhs);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$lhs `,` $rhs attr-dict `:` type($result)";
}

def Cast : Std_Op<"cast", [Pure]> {
  let arguments = (ins Scalar:$input, StrAttr:$target_type, StrAttr:$kind);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def Function : Std_Op<"function", [Pure]> {
  let arguments = (ins Variadic<Scalar>:$args, StrAttr:$name);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$args attr-dict `:` type($result)";
}

def Case : Std_Op<"case", [Pure]> {
  let arguments = (ins Variadic<Scalar>:$operands, BoolAttr:$has_else);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$operands attr-dict `:` type($result)";
}

def IsNull : Std_Op<"is_null", [Pure]> {
  let arguments = (ins Scalar:$input, BoolAttr:$negated);
  let results = (outs Bool:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def InList : Std_Op<"in_list", [Pure]> {
  let arguments = (ins Scalar:$input, Variadic<Scalar>:$list, BoolAttr:$negated);
  let results = (outs Bool:$result);
  let assemblyFormat = "$input `,` $list attr-dict `:` type($result)";
}

def Between : Std_Op<"between", [Pure]> {
  let arguments = (ins Scalar:$input, Scalar:$low, Scalar:$high, BoolAttr:$negated);
  let results = (outs Bool:$result);
  let assemblyFormat = "$input `,` $low `,` $high attr-dict `:` type($result)";
}

def JsonGet : Std_Op<"json_get", [Pure]> {
  // JSON document + dotted key path -> scalar/JSON value.
  let arguments = (ins Scalar:$document, Scalar:$path);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$document `,` $path attr-dict `:` type($result)";
}

def Search : Std_Op<"search", [Pure]> {
  // Full-text predicate over one or more searchable field expressions.
  // `query` is structured text; `language` defaults to `simple`.
  let arguments = (ins Variadic<Scalar>:$fields, StrAttr:$query,
                    OptionalAttr<StrAttr>:$language);
  let results = (outs Bool:$result);
  let assemblyFormat = "$fields attr-dict `:` type($result)";
}

def ArrayIndex : Std_Op<"array_index", [Pure]> {
  // Array + index -> element (negative indexes count from the end).
  let arguments = (ins Scalar:$items, Scalar:$index);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$items `,` $index attr-dict `:` type($result)";
}

def ArrayLiteral : Std_Op<"array_literal", [Pure]> {
  // Dense array constructor: variadic scalar items.
  let arguments = (ins Variadic<Scalar>:$items);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$items attr-dict `:` type($result)";
}

def CollectionCount : Std_Op<"collection_count", [Pure]> {
  // Correlated scalar count over an owned aggregate member collection.
  // `keys` are outer parent-key expressions paired positionally with
  // `member_columns` on `relation`; the frontend always supplies a constant
  // alias so emission stays deterministic.
  let arguments = (ins Variadic<Scalar>:$keys, StrAttr:$relation, StrAttr:$alias,
                    ListAttr<StrAttr>:$member_columns);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$keys attr-dict `:` type($result)";
}

def CollectionAggregate : Std_Op<"collection_aggregate", [Pure]> {
  // Correlated scalar aggregate over an owned aggregate member collection.
  let arguments = (ins Variadic<Scalar>:$keys, StrAttr:$relation, StrAttr:$alias,
                    StrAttr:$function, StrAttr:$field, BoolAttr:$distinct);
  let results = (outs Scalar:$result);
  let assemblyFormat = "$keys attr-dict `:` type($result)";
}

def DerivedAggregate : Std_Op<"derived_aggregate", [Pure]> {
  // Derived relation-level aggregate projection without extra operands.
  let arguments = (ins StrAttr:$relation, StrAttr:$alias, StrAttr:$derived_alias,
                    StrAttr:$function, StrAttr:$field, BoolAttr:$distinct);
  let results = (outs Plan:$result);
  let assemblyFormat = "attr-dict `:` type($result)";
}

def CollectionPredicate : Std_Op<"collection_predicate", [Pure]> {
  // Correlated EXISTS / NOT EXISTS predicate over an owned aggregate member
  // collection.  `keys` are outer parent-key expressions paired positionally
  // with the member join columns carried in `member.*` / `hop.*` attrs;
  // `quantifier` is any|all, and `field`/`operator`/`literal_kind`/
  // `literal_value` encode a structured member comparison (never raw SQL).
  let arguments = (ins Variadic<Scalar>:$keys, StrAttr:$quantifier,
                    StrAttr:$operator, StrAttr:$field,
                    StrAttr:$literal_kind, OptionalAttr<StrAttr>:$literal_value);
  let results = (outs Bool:$result);
  let assemblyFormat = "$keys attr-dict `:` type($result)";
}

def Like : Std_Op<"like", [Pure]> {
  let arguments = (ins Scalar:$input, Scalar:$pattern, BoolAttr:$negated,
                    StrAttr:$escape);
  let results = (outs Bool:$result);
  let assemblyFormat = "$input `,` $pattern attr-dict `:` type($result)";
}

// ---------------------------------------------------------------------------
// Source trivia / annotations
// ---------------------------------------------------------------------------

def Comment : Std_Op<"comment", [Pure]> {
  // Structured source trivia (SQL comments / hint comments) anchored to a
  // value.  Type-preserving wrapper: `input` and `result` must have the same
  // type (enforced by the verifier).
  //   kind      = line_dash | line_hash | block
  //   text      = original comment lexeme including delimiters
  //   placement = before | after (relative to the rendered input)
  let arguments = (ins Any:$input, StrAttr:$kind, StrAttr:$text,
                    StrAttr:$placement);
  let results = (outs Any:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

// ---------------------------------------------------------------------------
// DML / terminators
// ---------------------------------------------------------------------------

def Insert : Std_Op<"insert", [Effectful]> {
  let arguments = (ins Table:$table, AnyOf<[Plan, Rel]>:$input);
  let results = (outs Token:$result);
}

def Update : Std_Op<"update", [Effectful]> {
  let arguments = (ins Table:$table, AnyOf<[Plan, Rel]>:$input, Bool:$pred);
  let results = (outs Token:$result);
}

def Delete : Std_Op<"delete", [Effectful]> {
  let arguments = (ins Table:$table, Bool:$pred);
  let results = (outs Token:$result);
}

def Return : Std_Op<"return", [Terminator]> {
  let arguments = (ins Any:$value);
  let assemblyFormat = "$value attr-dict";
}

def Yield : Std_Op<"yield", [Terminator]> {
  let arguments = (ins Variadic<Any>:$values);
  let assemblyFormat = "$values attr-dict";
}

// ---------------------------------------------------------------------------
// G1 merge: ops that used to exist only in the execution dialect
// ---------------------------------------------------------------------------

def SemiJoin : Std_RelOp<"semi_join"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, AnyOf<[Plan, Rel]>:$sub,
                    AnyOf<[Scalar, Bool]>:$key, OptionalAttr<StrAttr>:$algorithm);
  let assemblyFormat = "$input `,` $sub `,` $key attr-dict `:` type($result)";
}

def SubqueryScan : Std_RelOp<"subquery_scan"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$plan);
  let assemblyFormat = "$plan attr-dict `:` type($result)";
}

def IterativeScan : Std_RelOp<"iterative_scan"> {
  let arguments = (ins AnyOf<[Plan, Rel]>:$base, AnyOf<[Plan, Rel]>:$recursive);
  let assemblyFormat = "$base `,` $recursive attr-dict `:` type($result)";
}

def DistinctOn : Std_RelOp<"distinct_on"> {
  // SQL DISTINCT ON: keep the first row per key in input order.
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$keys);
  let assemblyFormat = "$input `,` $keys attr-dict `:` type($result)";
}

def Returning : Std_Op<"returning", [Pure]> {
  // DML/RETURNING envelope: project the produced relation without changing it.
  let arguments = (ins Any:$input, Variadic<Scalar>:$exprs);
  let results = (outs Any:$result);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def GroupingSets : Std_RelOp<"grouping_sets"> {
  // GROUPING SETS / ROLLUP / CUBE sugar.  `sets` is `rollup`, `cube`, or a
  // `;`-separated list of comma-separated key indexes (`;` alone = ()).
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<Scalar>:$exprs,
                    I64Attr:$keys_len, ListAttr<AggSpec>:$aggs, StrAttr:$sets);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

def LateralJoin : Std_RelOp<"lateral_join"> {
  // LATERAL reference implementation: the right side is evaluated once and
  // cross-joined.  Correlated right sides are not modeled yet.
  let arguments = (ins AnyOf<[Plan, Rel]>:$left, AnyOf<[Plan, Rel]>:$right);
  let assemblyFormat = "$left `,` $right attr-dict `:` type($result)";
}

def ScalarSubquery : Std_Op<"scalar_subquery", [Pure, Region]> {
  // Uncorrelated scalar subquery: the region yields one relation; execution
  // keeps the first row.  Correlated subqueries are explicit Unsupported.
  let arguments = (ins Optional<AnyOf<[Plan, Rel]>>:$outer);
  let regions = (region AnyRegion:$body);
  let results = (outs AnyOf<[Plan, Rel]>:$result);
}

def Upsert : Std_RelOp<"upsert"> {
  // INSERT ... ON CONFLICT shape; the variadic expressions carry the target
  // columns and assignments.
  // Matches the MySQL ON DUPLICATE KEY UPDATE shape so legalize can treat the
  // rename as lossless; expression typing moves to Scalar with the bridge.
  let arguments = (ins AnyOf<[Plan, Rel]>:$input, Variadic<AnyOf<[Expr, Bool]>>:$exprs);
  let assemblyFormat = "$input `,` $exprs attr-dict `:` type($result)";
}

// Legacy opaque expression, kept so modules produced before expression SSA
// stay readable.  New lowering never emits it.
def ExprLegacy : Std_Op<"expr", [Pure]> {
  let arguments = (ins);
  let results = (outs AnyOf<[Bool, Scalar]>:$result);
  let assemblyFormat = "attr-dict `:` type($result)";
}

def Nested : Std_Op<"nested", [Pure]> {
  let arguments = (ins AnyOf<[Scalar, Bool]>:$expr);
  let results = (outs AnyOf<[Scalar, Bool]>:$result);
  let assemblyFormat = "$expr attr-dict `:` type($result)";
}

// ---------------------------------------------------------------------------
// Source encoding / style IR (diagnostic byte2byte e2e scaffold)
// ---------------------------------------------------------------------------

def EncodingStyle : Std_Op<"encoding_style", [Pure]> {
  // Type-preserving wrapper carrying exact source text encoding details as
  // structured chunks (`chunk.<i>.kind` + `chunk.<i>.text`).  This is a
  // diagnostic/e2e scaffold proving the IR channel preserves every byte; it
  // is removed in one nanopass step (`dendro_ir::encoding::strip_encoding_style`)
  // before optimization/execution.  It never stores one `raw_sql` string.
  let arguments = (ins Any:$input, StrAttr:$dialect, StrAttr:$profile,
                    StrAttr:$strategy, I64Attr:$chunk_count);
  let results = (outs Any:$result);
  let assemblyFormat = "$input attr-dict `:` type($result)";
}

def SyntaxNode : Std_Op<"syntax_node", [Pure]> {
  // Structured fallback syntax-tree node for parser-accepted statements whose
  // semantic lowering is not yet mapped; children are nested syntax nodes or
  // tokens in source order.
  let arguments = (ins Variadic<Any>:$children, StrAttr:$kind);
  let results = (outs Any:$result);
  let assemblyFormat = "$children attr-dict `:` type($result)";
}

def SyntaxToken : Std_Op<"syntax_token", [Pure]> {
  // Lexical leaf of the fallback syntax tree.
  let arguments = (ins StrAttr:$kind, StrAttr:$text);
  let results = (outs Any:$result);
  let assemblyFormat = "attr-dict `:` type($result)";
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

def Br : Std_Op<"br", [Terminator]> {
  let arguments = (ins Variadic<Any>:$operands);
  let successors = (successor AnySuccessor:$dest);
  let assemblyFormat = "$dest `(` $operands `)` attr-dict";
}

def CondBr : Std_Op<"cond_br", [Terminator]> {
  let arguments = (ins Bool:$cond, Variadic<Any>:$operands);
  let successors = (successor AnySuccessor:$then, AnySuccessor:$else);
  let assemblyFormat = "$cond `,` $then `,` $else `(` $operands `)` attr-dict";
}

def Unreachable : Std_Op<"unreachable", [Terminator]> {
  let arguments = (ins);
  let assemblyFormat = "attr-dict";
}

