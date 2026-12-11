# 设计：Dendro IR 的表达方式与 TableGen 机制

> 状态：决策草案（2026-12-02）。本文只定“IR 如何表达”和“生成机制”，不改变
> `DESIGN-ir-v2-ssa.md` 的 SSA/方言/迁移语义；两者冲突时以本文的**表达契约**为准，
> 语义仍以 v2 SSA 设计为准。
>
> 决策（2026-12-02）：
> 1. IR 定位选 **B：semantic IR**，不是 v1 `Plan` 的 transport。
> 2. 文本 canonical 选 **A：MLIR generic form**；pretty 只是可选 printer。
> 3. 生成机制：**复用 LLVM TableGen 前端**（`tblgen` crate 或
>    `llvm-tblgen --dump-json`），Rust 只写 backend；**不手写 TableGen 解析器**。
>    `melior`/`inkwell` 作为 API 设计参考，不作为当前 runtime 依赖。

## 1. 结论

1. **运行时手写，定义生成。** 与 MLIR 一样：`Module/Operation/Value/Block/Region`
   是手写 Rust；op/type/attr 的 schema、typed view、verifier、parser/printer 从
   `.td` 生成。
2. **`.td` 用真正的 TableGen**，支持 `class`/继承/`let`/`include`/`dag`/
   `multiclass`/`foreach`。不再维护 `regen_ops.rs` 里那个“无继承、无 let”的
   受限 DSL。
3. **canonical 文本是 MLIR generic form**。它不依赖 per-op parser，天然支持
   round-trip；pretty form 从 `assemblyFormat` 生成，先 printer 后 parser。
4. **关系值与标量值必须有真类型**：`!rel<...>`、`Scalar(SqlType)`；删除
   `Type::Other("plan")` / `Type::Other("expr")` 作为 producer。
5. **属性/region/successor 是一等公民**。`aggs.<i>.func` 这类 dotted string
   键不再进入 IR；改成结构化 attr。
6. **不把 MLIR 作为 runtime 依赖**（当前环境没有 MLIR 库；melior 需要 MLIR C API）。
   保持 `dendro-ir` 纯 Rust、IO-free；LLVM 只在**生成期**使用。

## 2. 为什么不是“直接把 MLIR/LLVM 当 IR”

| 方案 | 优点 | 代价 | 结论 |
|---|---|---|---|
| MLIR runtime（melior） | SSA/region/verifier/parser/passes/bytecode 全都有 | 需要安装 MLIR 23 + C++ 动态库；C API 仍 alpha；自定义 dialect 要 C++ 插件；部署变重 | 暂不采用；保留“文本兼容 MLIR generic form”作为退路 |
| LLVM IR（inkwell） | native codegen/JIT 成熟 | LLVM IR 没有 relation/schema，SQL 语义要全部编码；运行时依赖 LLVM | 不作为 SQL IR；仅未来 JIT 表达式时考虑 |
| 自研 runtime + TableGen 生成 | 依赖可控、部署轻、可保持 IO-free；仍复用 TableGen 前端 | 需要自己实现 IR runtime/verifier/passes | **采用** |

`melior` 的 `OperationBuilder::new("dendro.filter", ...)` +
`Context::set_allow_unregistered_dialects(true)` 可以构造未注册 op，但这样只得到
MLIR 的结构容器，拿不到 ODS 生成的 verifier/parser；要拿全就得写 C++ dialect。
这与“当前先把 SQL IR 表达定对”的目标不匹配。

`inkwell` 的价值是“安全 Rust wrapper 的 API 形态”（builder、ownership、lifetime），
不是 SQL IR 的载体。

## 3. 四层表达契约

### 3.1 内存表达（手写 Rust）

```rust
Module { ctx: Context, functions, ops, values, blocks, regions }

Operation {
    name: OpName,                  // interned
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    attrs: AttrDict,               // schema attrs + discardable attrs
    regions: Vec<RegionId>,
    successors: Vec<BlockId>,
    span: Option<Span>,
}

Type =
  | Rel(RelType)                   // columns: name + SqlType + nullable
  | Scalar(SqlType)                // reuse meta::SqlType
  | Table(TableRef)                // name + scope/catalog
  | Token
  | Tuple(Vec<Type>)
  | Unit

Attr =
  | Unit | Bool | Int | Float | Str
  | Symbol | Type(Type) | Array(Vec<Attr>) | Dict(BTreeMap<String, Attr>)
```

硬约束：

- 每个 Value 单定义；跨块用 block args；region 捕获必须显式。
- `Function` 的参数只保留一份（entry block args 是唯一事实源）。
- `std.field`（或 `std.column` 的新形态）必须接收 relation 操作数，列名/下标
  只用于诊断/发射；类型检查用 relation schema。
- `OpName`/`AttrKey` 用 interned symbol；文本层才用字符串。

### 3.2 定义表达（`.td`）

用真正的 TableGen 语法；`tools/tblgen/base.td` 是最小 ODS-like 基类：

```tablegen
def ins; def outs; def region; def successor;

class Dialect<string name> { string dialectName = name; }
class Type<string name> { string typeName = name; }
class Attr<string name> { string attrName = name; }
class Trait<string name> { string traitName = name; }

class Variadic<Type t> : Type<"variadic"> { Type elem = t; }
class Optional<Type t> : Type<"optional"> { Type elem = t; }
class AnyOf<list<Type> ts> : Type<"anyof"> { list<Type> alts = ts; }

class ListAttr<Attr a> : Attr<"list"> { Attr elem = a; }

class Op<Dialect d, string mnemonic, list<Trait> traits = []> {
  Dialect dialect = d;
  string opName = mnemonic;
  list<Trait> opTraits = traits;
  dag arguments = (ins);
  dag results = (outs);
  dag regions = (region);
  dag successors = (successor);
  string assemblyFormat = "";
  string portability = "portable";
  bit hasVerifier = 0;
}
```

op 定义示例（`tools/tblgen/ops.example.td`）：

```tablegen
def Filter : RelOp<"filter"> {
  let arguments = (ins Rel:$input, Bool:$pred);
  let assemblyFormat = "$input `,` $pred attr-dict `:` type($result)";
}

def Field : Op<Dendro, "field", [Pure]> {
  let arguments = (ins Rel:$input, I64Attr:$index, StrAttr:$name);
  let results = (outs Scalar:$result);
}

def Aggregate : RelOp<"aggregate"> {
  let arguments = (ins Rel:$input, Variadic<Scalar>:$exprs,
                    I64Attr:$keys_len, ListAttr<AggSpec>:$aggs);
  let regions = (region);
}
```

要点：

- `arguments` 同时承载 operand 和 attr；backend 按被引用 def 的 `!superclasses`
  区分 `Type` vs `Attr`。
- `Variadic<Scalar>` / `ListAttr<AggSpec>` 会展开成匿名 record；backend 需要
  递归解析 `elem`。
- 不再把 `aggs.<i>.func` 写进 attribute map；`AggSpec` 是结构化 attr。
- `regions = (region AnyRegion:$step)` 让 recursive CTE 真正有 region/block args。

### 3.3 文本表达（canonical）

canonical 用 MLIR generic form：

```text
module {
  func @q(%t: !table<users>) -> !rel<id: i64, name: text> {
  ^bb0:
    %0 = "std.scan"(%t) : (!table<users>) -> !rel<id: i64, name: text>
    %1 = "std.field"(%0) {index = 0, name = "id"} : (!rel<...>) -> !i64
    %2 = "std.literal"() {kind = "number", value = 10 : i64} : () -> !i64
    %3 = "std.gt"(%1, %2) : (!i64, !i64) -> !bool
    %4 = "std.filter"(%0, %3) : (!rel<...>, !bool) -> !rel<...>
    "std.return"(%4) : (!rel<...>) -> ()
  }
}
```

规则：

- generic form 是唯一 canonical；pretty 只是 printer（后续可加 parser）。
- 文本头带版本：`// dendro-ir 2.1`；SSA 编号、attr 排序、转义确定。
- `span/location` 可选，不参与结构等价。
- 不再维护两套手写 parser。S-expression 如确需保留，从同一 AST 生成。

### 3.4 验证表达

三层：

1. **结构 verifier（手写）**：arena id、def-use、block/region 嵌套、terminator、
   successor 目标。
2. **op verifier（生成）**：arity、port 类型、attr 类型/必填/默认、region 数量、
   trait 规则。
3. **语义分析（手写 pass）**：跨 region 支配、relation schema、effects/token
   串行、scope、占位符身份。

## 4. 生成机制

### 4.1 两个可选前端，同一套 backend

**A. `tblgen` crate（首选，网络/LLVM 链接可用时）**

需要 LLVM 21 的开发包，并让生成器找到 `llvm-config`：

```sh
TABLEGEN_210_PREFIX=/usr/lib/llvm-21 cargo run -p dendro-tblgen
```

```toml
[build-dependencies]
tblgen = { version = "0.10", default-features = false, features = ["llvm21-0"] }
```

```rust
let keeper = TableGenParser::new()
    .add_source_file("tools/tblgen/ops.example.td")?
    .add_include_directory("tools/tblgen")?
    .parse()?;
for op in keeper.all_derived_definitions("Op") {
    // op.str_value("opName"), op.dag_value("arguments"), ...
}
```

**B. `llvm-tblgen --dump-json`（零 FFI，当前环境已验证）**

```sh
llvm-tblgen -I tools/tblgen -dump-json tools/tblgen/ops.example.td > ops.json
```

JSON 顶层有 `!instanceof`（class → def 列表）和每个 record 的
`!superclasses`/`!locs`/`arguments`。Rust backend 用 `serde_json` 读取即可。
当前环境 `llvm-tblgen` 是 21.1.8，已验证 `base.td`/`ops.example.td` 能解析并
输出 `Op: [Aggregate, Field, Filter, RecursiveCte]`。

> **直接 link 状态（2026-12-02）**：`tblgen` 0.10 + feature `llvm21-0` 已在本机
> 成功编译并运行（`TABLEGEN_210_PREFIX=/usr/lib/llvm-21`）：`TableGenParser`
> 能解析同一份 ODS schema，`all_derived_definitions("Op")` 返回
> `Filter/Project`，`dag_value("arguments")` 能读到 `anonymous_0`
> （`Variadic<Rel>`）。因此两条前端都可行；仓库默认仍走 JSON（零 FFI），
> direct link 可作为可选 feature 后续接入。

### 4.2 backend 产物

```text
dendro-tblgen/                 # build-time only; no runtime deps
  src/main.rs                  # parse .td -> RecordSet
  src/records.rs               # resolve class/def/dag/list/anonymous
  src/backend/ops.rs           # ops_gen.rs
  src/backend/views.rs         # typed OpView/accessors/builders
  src/backend/verify.rs        # verify_gen.rs
  src/backend/asm.rs           # printer/parser from assemblyFormat
  src/backend/caps.rs          # capability keys/docs
```

生成物提交；`--check` 字节比较。建议加：

- `GENERATOR_VERSION`（生成器源码 hash）与 `SOURCE_HASH`（.td hash）分开；
- 每个生成文件头写 `source_hash` + `generator_version`；
- CI 跑 `regen --check`；普通 `cargo build` 不依赖 LLVM。

> **实施状态（2026-12-02，最小闭环）**：`tools/tblgen` 已是可运行的
> `dendro-tblgen` crate：`ops.example.td` → `llvm-tblgen --dump-json` →
> `out/ops.example.gen.rs`（standalone）或 `src/schema_std_gen.rs`（dendro-ir）；
> `--check` 做字节比较；`fixtures/ops.example.json` 让纯 Rust 测试不依赖 LLVM。
> `--target dendro-ir` 生成的文件作为唯一 runtime registry 编译，
> `OpInfo` 已扩展 `attrs/regions/successors`，`Constraint` 已加 `Scalar`；
> `tests/std_schema.rs` 验证 variadic/list attr/region/trait。旧 `dendro.*`
> 双轨 schema 已移除，runtime registry 只读 `schema_std_gen`。

### 4.3 为什么不让 `tblgen` 进 runtime

`tblgen` 链接 LLVM C++ 静态库，属于 build-time 工具链；`dendro-ir` runtime 必须
保持纯 Rust、IO-free（R1）。所以：

- 生成器独立 crate/xtask，不进入 `dendro-ir` 的 `[dependencies]`；
- 生成物提交，普通构建不需要 LLVM；
- 只有改 `.td`/生成器时才需要 LLVM dev 包。

## 5. 迁移计划

### P0：契约冻结（本文）

- 定稿四层表达、`.td` 基类、canonical 文本。
- 保留现有 `!plan` reader 作为兼容；新 producer 不再产生 `!plan`/`!expr`。

### P1：类型/关系值

- `model::Type` 改为 `Rel(RelType) | Scalar(SqlType) | Table | Token | Tuple | Unit`。
- `dendro-sql::ssa_bridge` 的 relation 值从 `!plan` 改为 `!rel<...>`；
  标量从 `!expr` 改为 `Scalar(SqlType)`。
- 增加 `std.field`（或改造 `std.column`）接收 relation + 列下标。
- `verify` 增加 relation schema 检查。
- 现有 golden/差分双跑，`!plan` 只读。

### P2：属性/region/successor

- `.td` 增加 attr/region/successor schema；生成 typed accessor + verifier。
- `std.aggregate`/`std.window` 的 dotted keys 改成结构化 attr。
- `std.cte`/`std.iterative_scan` 改成 region + block args。
- parser/printer/verifier 支持嵌套 region 和多 block。

### P3：文本 canonical 化

- 实现 generic form 的完整 parser/printer（多 block/region/attr/类型）。
- pretty form 从 `assemblyFormat` 生成 printer；parser 后置。
- 删除或降级 S-expression 手写实现。

### P4：生成器替换

- `dendro-tblgen` 读 `.td`，生成 `ops_gen.rs` + views + verify + asm。
- 删除 `regen_ops.rs` 的受限 DSL parser；`regen_caps` 复用同一 RecordSet。
- `--check` 接管 CI。

### P5：收口

- `Plan`/`StatementIr` 变 facade 或删除；`!plan` reader 删除。
- 旧文本 golden 迁移；`dendro-ir-opt` 提供 parse/print/verify。

## 6. 当前工具链事实

- `llvm-config --version` → 21.1.8；`llvm-tblgen` 可用；
  `/usr/lib/llvm-21/lib/libLLVMTableGen.a` 存在。
- `libclang` 21 可用（tblgen crate 的 bindgen 需要）。
- 没有安装 MLIR（无 `libMLIR*`），所以 melior 方案需要额外构建/安装 MLIR。
- `llvm-tblgen --dump-json` 已验证可解析 `base.td` + `ops.example.td`。

## 7. 未决问题

1. `Type::Scalar(SqlType)` 的 `SqlType` 是否需要 `serde` 稳定面？当前
   `meta::SqlType` 已 derive serde，可直接复用。
2. `Attr::Float` 的 `Eq/Hash` 语义：用 ordered bits 还是 `Decimal(String)`？
   建议 SQL 数值用 `Decimal`/字符串，避免 f64 进入 IR 等价判定。
3. `OpName`/`AttrKey` interning 的时机：P1 可先用 `&'static str`/`String`，
   P2 再引入 `Context`。
4. `assemblyFormat` 的 directive 子集：先支持 `$operand`、`$attr`、`type($x)`、
   `attr-dict`、`functional-type`、optional group；其余显式报错。
5. 是否保留 S-expression：若 Go/Zig 前端只消费 generic form，建议删除，减少
   一套 parser 维护面。