// Dendro IR constraint declarations shared by every dialect file.
//
// These keys are what `Ops`/`Constraint` match on in the verifier.  Only the
// declaration order matters (Any > AnyOf > Plan|Rel|Bool|Expr|Table|Token).
// The std dialect itself lives in `tools/tblgen/std.td`; `ops/*.td` only holds
// the per-dialect op extensions.

def Plan  : Std_Type<"plan">;   // v1 structural bridge relation: !plan
def Rel   : Std_Type<"rel">;    // typed relation: !rel<...>
def Bool  : Std_Type<"bool">;   // predicate / condition
def Expr  : Std_Type<"expr">;   // opaque scalar expression (P1c-1); SSA in P1c-2
def Scalar: Std_Type<"scalar">; // scalar expression (typed/SSA)
def Table : Std_Type<"table">;  // table symbol: !table<...>
def Token : Std_Type<"token">;  // effect token (DDL/DML serialization)
def Any   : Std_Type<"any">;    // no constraint (constants, terminators, ...)
