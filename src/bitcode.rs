//! Dendro bitcode v0: LLVM-bitstream-style container for the operator VM.
//!
//! The container follows the LLVM bitstream principles (magic, 32-bit words,
//! blocks, unabbreviated records, VBR operands) but defines dendro block IDs and
//! record codes.  It is not LLVM IR and does not use LLVM's module blocks.
//!
//! v0 encodes an operator DAG per fragment.  Scalar programs, types, strings and
//! annotations are deliberately deferred to later records; the container and
//! reader/writer boundaries are in place so they can be added without changing
//! the execution model.

pub const MAGIC: [u8; 4] = [0x42, 0x43, 0xC0, 0xDE];
pub const FORMAT_VERSION: u32 = 0;
pub const ISA_VERSION: u32 = 0;

/// Read/write compatibility window for the wire format.  Bump `current` when
/// writing a new format and `min_read` when older files stop being readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionPolicy {
    pub current: u32,
    pub min_read: u32,
}

impl VersionPolicy {
    pub const fn new(current: u32, min_read: u32) -> Self {
        Self { current, min_read }
    }

    /// True when this build can decode a file with `version`.
    pub fn can_read(&self, version: u32) -> bool {
        version >= self.min_read && version <= self.current
    }

    /// True for a readable file that predates the current writer.
    pub fn needs_upgrade(&self, version: u32) -> bool {
        self.can_read(version) && version < self.current
    }
}

pub const VERSION_POLICY: VersionPolicy = VersionPolicy::new(FORMAT_VERSION, FORMAT_VERSION);

use std::collections::BTreeMap;

use crate::scalar::{ArithOp, CompareOp, ScalarProgram, ScalarStep, Value};

const ROOT_BLOCK: u32 = 8;
const REC_HEADER: u32 = 1;
const REC_FRAGMENT: u32 = 2;
const REC_OPERATOR: u32 = 3;
const REC_SCALAR: u32 = 4;
const REC_EXCHANGE: u32 = 5;
const REC_ANNOTATION: u32 = 6;
const REC_METADATA: u32 = 7;
const REC_POLICY: u32 = 8;
const REC_SCHEMA: u32 = 9;
const REC_COLUMNS: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortRefRecord {
    pub operator: u32,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opcode {
    SourceCurrentPoint = 1,
    SourceCurrentRange = 2,
    SourceMainColumnar = 3,
    SourceHistoryScan = 4,
    SourceRowFallback = 5,
    SourceMainPlusDelta = 6,
    SourceRemoteScan = 7,
    SourceValues = 8,
    SourceRecursiveInput = 9,
    Filter = 20,
    Project = 21,
    JoinHash = 22,
    JoinMerge = 23,
    JoinNestedLoop = 24,
    AggregateHash = 25,
    AggregateStream = 26,
    Sort = 27,
    Window = 29,
    Limit = 28,
    ExchangeBroadcast = 30,
    ExchangeHash = 31,
    ExchangeGather = 32,
    ExchangePassthrough = 33,
    SinkResult = 40,
    SinkInsert = 41,
    SinkUpdate = 42,
    SinkDelete = 43,
    SinkMerge = 44,
    SinkUpsert = 45,
    SinkReturning = 46,
    SinkLoad = 47,
    SinkExport = 48,
    SinkCopy = 49,
    PolicyFilter = 50,
    SemiJoin = 51,
    SetOpUnion = 52,
    SetOpExcept = 53,
    SetOpIntersect = 54,
    Distinct = 55,
    DmlInsert = 56,
    DmlUpdate = 57,
    DmlDelete = 58,
    DmlMerge = 59,
    DmlUpsert = 60,
    DmlReturning = 61,
    IoLoad = 62,
    IoExport = 63,
    IoCopy = 64,
    RecursiveCte = 65,
    DistinctOn = 66,
}

impl Opcode {
    pub fn as_u32(self) -> u32 {
        self as u32
    }

    pub fn from_u32(value: u32) -> Result<Self, String> {
        match value {
            1 => Ok(Self::SourceCurrentPoint),
            2 => Ok(Self::SourceCurrentRange),
            3 => Ok(Self::SourceMainColumnar),
            4 => Ok(Self::SourceHistoryScan),
            5 => Ok(Self::SourceRowFallback),
            6 => Ok(Self::SourceMainPlusDelta),
            7 => Ok(Self::SourceRemoteScan),
            8 => Ok(Self::SourceValues),
            9 => Ok(Self::SourceRecursiveInput),
            20 => Ok(Self::Filter),
            21 => Ok(Self::Project),
            22 => Ok(Self::JoinHash),
            23 => Ok(Self::JoinMerge),
            24 => Ok(Self::JoinNestedLoop),
            25 => Ok(Self::AggregateHash),
            26 => Ok(Self::AggregateStream),
            27 => Ok(Self::Sort),
            29 => Ok(Self::Window),
            28 => Ok(Self::Limit),
            30 => Ok(Self::ExchangeBroadcast),
            31 => Ok(Self::ExchangeHash),
            32 => Ok(Self::ExchangeGather),
            33 => Ok(Self::ExchangePassthrough),
            40 => Ok(Self::SinkResult),
            41 => Ok(Self::SinkInsert),
            42 => Ok(Self::SinkUpdate),
            43 => Ok(Self::SinkDelete),
            44 => Ok(Self::SinkMerge),
            45 => Ok(Self::SinkUpsert),
            46 => Ok(Self::SinkReturning),
            47 => Ok(Self::SinkLoad),
            48 => Ok(Self::SinkExport),
            49 => Ok(Self::SinkCopy),
            50 => Ok(Self::PolicyFilter),
            51 => Ok(Self::SemiJoin),
            52 => Ok(Self::SetOpUnion),
            53 => Ok(Self::SetOpExcept),
            54 => Ok(Self::SetOpIntersect),
            55 => Ok(Self::Distinct),
            56 => Ok(Self::DmlInsert),
            57 => Ok(Self::DmlUpdate),
            58 => Ok(Self::DmlDelete),
            59 => Ok(Self::DmlMerge),
            60 => Ok(Self::DmlUpsert),
            61 => Ok(Self::DmlReturning),
            62 => Ok(Self::IoLoad),
            63 => Ok(Self::IoExport),
            64 => Ok(Self::IoCopy),
            65 => Ok(Self::RecursiveCte),
            66 => Ok(Self::DistinctOn),
            other => Err(format!("unknown bitcode opcode {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodeOperator {
    pub id: u32,
    pub opcode: u32,
    pub inputs: Vec<PortRefRecord>,
    pub outputs: Vec<PortRefRecord>,
    pub payload: Vec<u32>,
    pub scalars: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodeFragment {
    pub id: u32,
    pub operators: Vec<BitcodeOperator>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodeExchange {
    pub kind: u32,
    pub partition_keys: Vec<u32>,
    pub source_fragment: u32,
    pub target_fragment: u32,
    pub source: u32,
    pub target: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodeMetadata {
    pub catalog_version: String,
    pub stats_version: String,
    pub plan_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodeAnnotation {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitcodePolicy {
    pub policy_id: u32,
    pub table: String,
    pub command: u32,
    pub permissive: bool,
    pub uses_barrier: bool,
    pub catalog_version: String,
    pub using_scalar: Option<u32>,
    pub check_scalar: Option<u32>,
    pub roles: Vec<String>,
    /// Policy ids folded into this synthetic predicate (RLS combination).
    pub members: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BitcodeProgram {
    pub format_version: u32,
    pub isa_version: u32,
    pub scalar_programs: Vec<ScalarProgram>,
    pub fragments: Vec<BitcodeFragment>,
    pub exchanges: Vec<BitcodeExchange>,
    pub annotations: Vec<BitcodeAnnotation>,
    pub metadata: Option<BitcodeMetadata>,
    pub policies: Vec<BitcodePolicy>,
    /// Record code -> operand names.  Travels with the file so a reader knows
    /// what each field means without compiling against this version.
    pub record_schema: BTreeMap<u32, Vec<String>>,
    /// Operator output schemas: (fragment, operator, columns).
    pub columns: Vec<(u32, u32, crate::model::RelType)>,
}

/// Resource limits for decoding untrusted bitcode (H6 safety contract).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitcodeLimits {
    pub max_bytes: usize,
    pub max_fragments: usize,
    pub max_operators: usize,
    pub max_scalars: usize,
    pub max_exchanges: usize,
}

impl Default for BitcodeLimits {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            max_fragments: 1024,
            max_operators: 100_000,
            max_scalars: 100_000,
            max_exchanges: 100_000,
        }
    }
}

impl BitcodeProgram {
    /// Reject a program that exceeds the host's resource budget.
    pub fn check_limits(&self, limits: &BitcodeLimits) -> Result<(), String> {
        let bytes = encode(self)?.len();
        if bytes > limits.max_bytes {
            return Err(format!("bitcode: {bytes} bytes exceeds {}", limits.max_bytes));
        }
        if self.fragments.len() > limits.max_fragments {
            return Err(format!(
                "bitcode: {} fragments exceeds {}",
                self.fragments.len(),
                limits.max_fragments
            ));
        }
        let operators: usize = self.fragments.iter().map(|fragment| fragment.operators.len()).sum();
        if operators > limits.max_operators {
            return Err(format!(
                "bitcode: {operators} operators exceeds {}",
                limits.max_operators
            ));
        }
        if self.scalar_programs.len() > limits.max_scalars {
            return Err(format!(
                "bitcode: {} scalars exceeds {}",
                self.scalar_programs.len(),
                limits.max_scalars
            ));
        }
        if self.exchanges.len() > limits.max_exchanges {
            return Err(format!(
                "bitcode: {} exchanges exceeds {}",
                self.exchanges.len(),
                limits.max_exchanges
            ));
        }
        Ok(())
    }

    /// Check this program against a read window, e.g. before decoding a file
    /// from an older node during a rolling upgrade.
    pub fn check_version(&self, policy: VersionPolicy) -> Result<(), String> {
        if policy.can_read(self.format_version) {
            Ok(())
        } else {
            Err(format!(
                "bitcode: format version {} outside read window {}..={}",
                self.format_version, policy.min_read, policy.current
            ))
        }
    }

    pub fn new() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            isa_version: ISA_VERSION,
            scalar_programs: Vec::new(),
            fragments: Vec::new(),
            exchanges: Vec::new(),
            annotations: Vec::new(),
            metadata: None,
            policies: Vec::new(),
            record_schema: default_record_schema(),
            columns: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for (fragment_index, fragment) in self.fragments.iter().enumerate() {
            if fragment.id != fragment_index as u32 {
                return Err(format!(
                    "fragment {fragment_index} has id {}, expected {fragment_index}",
                    fragment.id
                ));
            }
            for (operator_index, operator) in fragment.operators.iter().enumerate() {
                if operator.id != operator_index as u32 {
                    return Err(format!(
                        "fragment {fragment_index}: operator {operator_index} has id {}",
                        operator.id
                    ));
                }
                Opcode::from_u32(operator.opcode)?;
                for scalar in &operator.scalars {
                    if *scalar as usize >= self.scalar_programs.len() {
                        return Err(format!(
                            "fragment {fragment_index}: operator {} references missing scalar {scalar}",
                            operator.id
                        ));
                    }
                }
                for input in &operator.inputs {
                    if input.operator >= operator.id {
                        return Err(format!(
                            "fragment {fragment_index}: operator {} input {} is not earlier",
                            operator.id, input.operator
                        ));
                    }
                    if input.operator as usize >= fragment.operators.len() {
                        return Err(format!(
                            "fragment {fragment_index}: operator {} input {} is missing",
                            operator.id, input.operator
                        ));
                    }
                }
                for output in &operator.outputs {
                    if output.operator != operator.id {
                        return Err(format!(
                            "fragment {fragment_index}: operator {} output points at {}",
                            operator.id, output.operator
                        ));
                    }
                }
            }
        }
        for policy in &self.policies {
            if let Some(scalar) = policy.using_scalar {
                if scalar as usize >= self.scalar_programs.len() {
                    return Err("bitcode: policy using scalar missing".to_string());
                }
            }
            if let Some(scalar) = policy.check_scalar {
                if scalar as usize >= self.scalar_programs.len() {
                    return Err("bitcode: policy check scalar missing".to_string());
                }
            }
        }
        for exchange in &self.exchanges {
            if exchange.kind > 3 {
                return Err(format!("bitcode: unknown exchange kind {}", exchange.kind));
            }
            let source = self
                .fragments
                .get(exchange.source_fragment as usize)
                .ok_or_else(|| "bitcode: exchange source fragment missing".to_string())?;
            let target = self
                .fragments
                .get(exchange.target_fragment as usize)
                .ok_or_else(|| "bitcode: exchange target fragment missing".to_string())?;
            if exchange.source as usize >= source.operators.len() {
                return Err("bitcode: exchange source operator missing".to_string());
            }
            if exchange.target as usize >= target.operators.len() {
                return Err("bitcode: exchange target operator missing".to_string());
            }
        }
        Ok(())
    }
}

impl Default for BitcodeProgram {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Bit-level writer
// ---------------------------------------------------------------------------

struct BitWriter {
    bytes: Vec<u8>,
    bit: usize,
    block_lengths: Vec<usize>,
    code_size: u32,
    code_sizes: Vec<u32>,
    /// Record code -> abbrev id, per open block.
    abbrevs: Vec<(u32, u32)>,
    /// When false every record is written in the general (unabbreviated) form.
    use_abbrevs: bool,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit: 0,
            block_lengths: Vec::new(),
            code_size: 2,
            code_sizes: Vec::new(),
            abbrevs: Vec::new(),
            use_abbrevs: true,
        }
    }

    fn write_bits(&mut self, value: u64, width: u32) {
        for index in 0..width {
            let bit = ((value >> index) & 1) as u8;
            let byte = self.bit / 8;
            if byte == self.bytes.len() {
                self.bytes.push(0);
            }
            if bit != 0 {
                self.bytes[byte] |= 1 << (self.bit % 8);
            }
            self.bit += 1;
        }
    }

    fn align32(&mut self) {
        while !self.bit.is_multiple_of(32) {
            self.write_bits(0, 1);
        }
    }

    fn write_vbr(&mut self, width: u32, mut value: u64) {
        let payload = width - 1;
        let mask = (1u64 << payload) - 1;
        loop {
            let chunk = value & mask;
            value >>= payload;
            let continuation = value != 0;
            let encoded = if continuation {
                chunk | (1u64 << payload)
            } else {
                chunk
            };
            self.write_bits(encoded, width);
            if !continuation {
                break;
            }
        }
    }

    fn write_record(&mut self, code: u32, operands: &[u32]) {
        if self.use_abbrevs && self.code_size >= 4 {
            let id = self.abbrev_for(code);
            self.write_bits(u64::from(id), self.code_size);
            self.write_vbr(6, operands.len() as u64);
            for operand in operands {
                self.write_vbr(6, u64::from(*operand));
            }
            return;
        }
        self.write_bits(3, self.code_size); // UNABBREV_RECORD
        self.write_vbr(6, u64::from(code));
        self.write_vbr(6, operands.len() as u64);
        for operand in operands {
            self.write_vbr(6, u64::from(*operand));
        }
    }

    /// Abbreviation id for a record code, defined on first use.  The definition
    /// is [Literal(code), Array(Vbr6)]: the record code vanishes from every
    /// record and the operands travel as one length-prefixed VBR6 array.
    fn abbrev_for(&mut self, code: u32) -> u32 {
        if let Some((_, id)) = self.abbrevs.iter().find(|(known, _)| *known == code) {
            return *id;
        }
        let id = 4 + self.abbrevs.len() as u32;
        self.abbrevs.push((code, id));
        self.write_bits(2, self.code_size); // DEFINE_ABBREV
        self.write_vbr(5, 3); // operand descriptors
        self.write_bits(1, 1); // literal code
        self.write_vbr(8, u64::from(code));
        self.write_bits(0, 1); // not literal
        self.write_bits(3, 3); // Array
        self.write_bits(0, 1); // element is encoded
        self.write_bits(2, 3); // VBR
        self.write_vbr(5, 6);
        id
    }

    fn enter_block(&mut self, block_id: u32) {
        self.write_bits(1, self.code_size); // ENTER_SUBBLOCK
        self.write_vbr(8, u64::from(block_id));
        self.write_vbr(4, 4); // new code length (abbrev id width)
        self.code_sizes.push(self.code_size);
        self.code_size = 4;
        self.align32();
        self.block_lengths.push(self.bytes.len());
        self.write_bits(0, 32); // placeholder
    }

    fn end_block(&mut self) {
        self.write_bits(0, self.code_size); // END_BLOCK
        self.align32();
        self.code_size = self.code_sizes.pop().unwrap_or(2);
        self.abbrevs.clear();
        let position = self.block_lengths.pop().expect("balanced blocks");
        let words = (self.bytes.len() - position - 4) / 4;
        self.bytes[position..position + 4].copy_from_slice(&(words as u32).to_le_bytes());
    }
}

// ---------------------------------------------------------------------------
// Bit-level reader
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum AbbrevOp {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array(Box<AbbrevOp>),
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
    code_size: u32,
    code_sizes: Vec<u32>,
    abbrevs: Vec<Vec<AbbrevOp>>,
    abbrev_scopes: Vec<Vec<Vec<AbbrevOp>>>,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            bit: 0,
            code_size: 2,
            code_sizes: Vec::new(),
            abbrevs: Vec::new(),
            abbrev_scopes: Vec::new(),
        }
    }

    fn read_bits(&mut self, width: u32) -> Result<u64, String> {
        let mut value = 0u64;
        for index in 0..width {
            let byte = self.bit / 8;
            if byte >= self.bytes.len() {
                return Err("bitcode: unexpected end of stream".to_string());
            }
            let bit = (self.bytes[byte] >> (self.bit % 8)) & 1;
            value |= u64::from(bit) << index;
            self.bit += 1;
        }
        Ok(value)
    }

    fn align32(&mut self) {
        while !self.bit.is_multiple_of(32) {
            self.bit += 1;
        }
    }

    fn read_vbr(&mut self, width: u32) -> Result<u64, String> {
        let payload = width - 1;
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let chunk = self.read_bits(width)?;
            value |= (chunk & ((1u64 << payload) - 1)) << shift;
            if chunk & (1u64 << payload) == 0 {
                return Ok(value);
            }
            shift += payload;
            if shift > 63 {
                return Err("bitcode: VBR overflow".to_string());
            }
        }
    }

    fn read_record(&mut self) -> Result<Option<(u32, Vec<u32>)>, String> {
        let abbrev = self.read_bits(self.code_size)?;
        match abbrev {
            0 => {
                self.code_size = self.code_sizes.pop().unwrap_or(2);
                if let Some(scope) = self.abbrev_scopes.pop() {
                    self.abbrevs = scope;
                }
                Ok(None)
            }
            1 => Err("bitcode: nested block not supported in v0".to_string()),
            3 => {
                let code = self.read_vbr(6)? as u32;
                let count = self.read_vbr(6)? as usize;
                let mut operands = Vec::with_capacity(count);
                for _ in 0..count {
                    operands.push(self.read_vbr(6)? as u32);
                }
                Ok(Some((code, operands)))
            }
            2 => {
                self.read_abbrev()?;
                self.read_record()
            }
            other => {
                let index = (other as usize).checked_sub(4).ok_or_else(|| {
                    format!("bitcode: unknown abbrev id {other}")
                })?;
                let ops = self
                    .abbrevs
                    .get(index)
                    .cloned()
                    .ok_or_else(|| format!("bitcode: unknown abbrev id {other}"))?;
                self.read_abbreviated(&ops).map(Some)
            }
        }
    }

    fn read_abbrev(&mut self) -> Result<(), String> {
        let count = self.read_vbr(5)? as usize;
        let mut ops: Vec<AbbrevOp> = Vec::with_capacity(count);
        for _ in 0..count {
            if self.read_bits(1)? != 0 {
                ops.push(AbbrevOp::Literal(self.read_vbr(8)?));
                continue;
            }
            match self.read_bits(3)? as u32 {
                1 => ops.push(AbbrevOp::Fixed(self.read_vbr(5)? as u32)),
                2 => ops.push(AbbrevOp::Vbr(self.read_vbr(5)? as u32)),
                3 => ops.push(AbbrevOp::Array(Box::new(AbbrevOp::Literal(0)))),
                other => {
                    return Err(format!("bitcode: unsupported abbrev encoding {other}"));
                }
            }
        }
        let mut resolved: Vec<AbbrevOp> = Vec::with_capacity(ops.len());
        let mut iter = ops.into_iter();
        while let Some(op) = iter.next() {
            match op {
                AbbrevOp::Array(_) => {
                    let element = iter.next().ok_or_else(|| {
                        "bitcode: array abbrev without element".to_string()
                    })?;
                    match element {
                        AbbrevOp::Fixed(_) | AbbrevOp::Vbr(_) => {
                            resolved.push(AbbrevOp::Array(Box::new(element)));
                        }
                        _ => return Err("bitcode: invalid array element".to_string()),
                    }
                }
                other => resolved.push(other),
            }
        }
        self.abbrevs.push(resolved);
        Ok(())
    }

    fn read_abbreviated(&mut self, ops: &[AbbrevOp]) -> Result<(u32, Vec<u32>), String> {
        let mut values: Vec<u32> = Vec::new();
        for op in ops {
            match op {
                AbbrevOp::Literal(value) => values.push(*value as u32),
                AbbrevOp::Fixed(width) => values.push(self.read_bits(*width)? as u32),
                AbbrevOp::Vbr(width) => values.push(self.read_vbr(*width)? as u32),
                AbbrevOp::Array(element) => {
                    let count = self.read_vbr(6)? as usize;
                    for _ in 0..count {
                        let value = match &**element {
                            AbbrevOp::Fixed(width) => self.read_bits(*width)? as u32,
                            AbbrevOp::Vbr(width) => self.read_vbr(*width)? as u32,
                            _ => return Err("bitcode: unsupported array element".to_string()),
                        };
                        values.push(value);
                    }
                }
            }
        }
        if values.is_empty() {
            return Err("bitcode: abbrev record without code".to_string());
        }
        let code = values.remove(0);
        Ok((code, values))
    }
}

/// Reference integrity tag for untrusted bitcode: FNV-1a over key + canonical
/// encoding.  Hosts with a real threat model should replace it with a MAC.
pub fn signature(program: &BitcodeProgram, key: &[u8]) -> Result<u64, String> {
    let bytes = encode(program)?;
    let mut material = key.to_vec();
    material.extend(bytes);
    Ok(crate::plan_key::fnv1a64(&material))
}

pub fn verify_signature(
    program: &BitcodeProgram,
    key: &[u8],
    expected: u64,
) -> Result<(), String> {
    let actual = signature(program, key)?;
    if actual == expected {
        Ok(())
    } else {
        Err("bitcode: signature mismatch".to_string())
    }
}

pub fn encode(program: &BitcodeProgram) -> Result<Vec<u8>, String> {
    encode_with(program, true)
}

/// General (unabbreviated) encoding.  Used to measure what abbreviations save
/// and to cross-check the two encodings decode identically.
pub fn encode_unabbreviated(program: &BitcodeProgram) -> Result<Vec<u8>, String> {
    encode_with(program, false)
}

fn encode_with(program: &BitcodeProgram, use_abbrevs: bool) -> Result<Vec<u8>, String> {
    program.validate()?;
    let mut writer = BitWriter::new();
    writer.use_abbrevs = use_abbrevs;
    for byte in MAGIC {
        writer.write_bits(u64::from(byte), 8);
    }
    writer.enter_block(ROOT_BLOCK);
    let schema = if program.record_schema.is_empty() {
        default_record_schema()
    } else {
        program.record_schema.clone()
    };
    for (code, names) in &schema {
        let mut operands = vec![*code, names.len() as u32];
        for name in names {
            encode_string(&mut operands, name);
        }
        writer.write_record(REC_SCHEMA, &operands);
    }
    writer.write_record(REC_HEADER, &[program.format_version, program.isa_version]);
    for scalar in &program.scalar_programs {
        writer.write_record(REC_SCALAR, &encode_scalar_program(scalar));
    }
    for exchange in &program.exchanges {
        let mut operands = vec![
            exchange.kind,
            exchange.source_fragment,
            exchange.target_fragment,
            exchange.source,
            exchange.target,
            exchange.partition_keys.len() as u32,
        ];
        operands.extend(exchange.partition_keys.iter().copied());
        writer.write_record(REC_EXCHANGE, &operands);
    }
    if let Some(metadata) = &program.metadata {
        let mut operands = Vec::new();
        encode_string(&mut operands, &metadata.catalog_version);
        encode_string(&mut operands, &metadata.stats_version);
        encode_string(&mut operands, &metadata.plan_hash);
        writer.write_record(REC_METADATA, &operands);
    }
    for annotation in &program.annotations {
        let mut operands = Vec::new();
        encode_string(&mut operands, &annotation.key);
        encode_string(&mut operands, &annotation.value);
        writer.write_record(REC_ANNOTATION, &operands);
    }
    for policy in &program.policies {
        let mut operands = vec![
            policy.policy_id,
            policy.command,
            u32::from(policy.permissive),
            u32::from(policy.uses_barrier),
            policy.using_scalar.unwrap_or(u32::MAX),
            policy.check_scalar.unwrap_or(u32::MAX),
        ];
        encode_string(&mut operands, &policy.catalog_version);
        encode_string(&mut operands, &policy.table);
        operands.push(policy.roles.len() as u32);
        for role in &policy.roles {
            encode_string(&mut operands, role);
        }
        operands.push(policy.members.len() as u32);
        operands.extend(policy.members.iter().copied());
        writer.write_record(REC_POLICY, &operands);
    }
    for fragment in &program.fragments {
        writer.write_record(REC_FRAGMENT, &[fragment.id]);
        for operator in &fragment.operators {
            let mut operands = vec![
                fragment.id,
                operator.id,
                operator.opcode,
                operator.inputs.len() as u32,
            ];
            for input in &operator.inputs {
                operands.push(input.operator);
                operands.push(u32::from(input.port));
            }
            operands.push(operator.outputs.len() as u32);
            for output in &operator.outputs {
                operands.push(output.operator);
                operands.push(u32::from(output.port));
            }
            operands.push(operator.payload.len() as u32);
            operands.extend(operator.payload.iter().copied());
            operands.push(operator.scalars.len() as u32);
            operands.extend(operator.scalars.iter().copied());
            writer.write_record(REC_OPERATOR, &operands);
        }
    }
    for (fragment, operator, columns) in &program.columns {
        let mut operands = vec![*fragment, *operator];
        encode_rel_type(&mut operands, columns);
        writer.write_record(REC_COLUMNS, &operands);
    }
    writer.end_block();
    Ok(writer.bytes)
}

pub fn decode(bytes: &[u8]) -> Result<BitcodeProgram, String> {
    if bytes.len() < MAGIC.len() || bytes[..MAGIC.len()] != MAGIC {
        return Err("bitcode: bad magic".to_string());
    }
    let mut reader = BitReader::new(&bytes[MAGIC.len()..]);
    let abbrev = reader.read_bits(2)?;
    if abbrev != 1 {
        return Err("bitcode: expected root block".to_string());
    }
    let block_id = reader.read_vbr(8)? as u32;
    if block_id != ROOT_BLOCK {
        return Err(format!("bitcode: unexpected root block {block_id}"));
    }
    let _code_len = reader.read_vbr(4)?;
    reader.code_sizes.push(reader.code_size);
    reader.code_size = 4;
    reader.align32();
    let _length_words = reader.read_bits(32)?;

    let mut program = BitcodeProgram::new();
    let mut current_fragment: Option<BitcodeFragment> = None;
    while let Some((code, operands)) = reader.read_record()? {
        match code {
            REC_SCHEMA => {
                let mut cursor = ScalarCursor {
                    operands: &operands,
                    index: 0,
                };
                let record = cursor.next()?;
                let count = cursor.next()? as usize;
                let mut names = Vec::with_capacity(count);
                for _ in 0..count {
                    names.push(decode_string(&mut cursor)?);
                }
                cursor.finish()?;
                program.record_schema.insert(record, names);
            }
            REC_HEADER => {
                if operands.len() != 2 {
                    return Err("bitcode: malformed header".to_string());
                }
                program.format_version = operands[0];
                program.isa_version = operands[1];
                if program.format_version != FORMAT_VERSION {
                    return Err(format!(
                        "bitcode: unsupported format version {}",
                        program.format_version
                    ));
                }
                if program.isa_version != ISA_VERSION {
                    return Err(format!(
                        "bitcode: unsupported ISA version {}",
                        program.isa_version
                    ));
                }
            }
            REC_COLUMNS => {
                let mut cursor = ScalarCursor {
                    operands: &operands,
                    index: 0,
                };
                let fragment = cursor.next()?;
                let operator = cursor.next()?;
                let columns = decode_rel_type(&mut cursor)?;
                cursor.finish()?;
                program.columns.push((fragment, operator, columns));
            }
            REC_FRAGMENT => {
                if operands.len() != 1 {
                    return Err("bitcode: malformed fragment".to_string());
                }
                if let Some(fragment) = current_fragment.take() {
                    program.fragments.push(fragment);
                }
                current_fragment = Some(BitcodeFragment {
                    id: operands[0],
                    operators: Vec::new(),
                });
            }
            REC_OPERATOR => {
                let fragment = current_fragment
                    .as_mut()
                    .ok_or_else(|| "bitcode: operator before fragment".to_string())?;
                let mut index = 0usize;
                let next = |index: &mut usize| -> Result<u32, String> {
                    let value = operands
                        .get(*index)
                        .copied()
                        .ok_or_else(|| "bitcode: truncated operator".to_string())?;
                    *index += 1;
                    Ok(value)
                };
                let fragment_id = next(&mut index)?;
                if fragment_id != fragment.id {
                    return Err("bitcode: operator fragment mismatch".to_string());
                }
                let id = next(&mut index)?;
                let opcode = next(&mut index)?;
                let input_count = next(&mut index)? as usize;
                let mut inputs = Vec::with_capacity(input_count);
                for _ in 0..input_count {
                    inputs.push(PortRefRecord {
                        operator: next(&mut index)?,
                        port: next(&mut index)? as u16,
                    });
                }
                let output_count = next(&mut index)? as usize;
                let mut outputs = Vec::with_capacity(output_count);
                for _ in 0..output_count {
                    outputs.push(PortRefRecord {
                        operator: next(&mut index)?,
                        port: next(&mut index)? as u16,
                    });
                }
                let payload_count = next(&mut index)? as usize;
                let mut payload = Vec::with_capacity(payload_count);
                for _ in 0..payload_count {
                    payload.push(next(&mut index)?);
                }
                let scalar_count = next(&mut index)? as usize;
                let mut scalars = Vec::with_capacity(scalar_count);
                for _ in 0..scalar_count {
                    scalars.push(next(&mut index)?);
                }
                if index != operands.len() {
                    return Err("bitcode: trailing operator operands".to_string());
                }
                fragment.operators.push(BitcodeOperator {
                    id,
                    opcode,
                    inputs,
                    outputs,
                    payload,
                    scalars,
                });
            }
            REC_SCALAR => {
                program
                    .scalar_programs
                    .push(decode_scalar_program(&operands)?);
            }

            REC_EXCHANGE => {
                if operands.len() < 6 {
                    return Err("bitcode: malformed exchange".to_string());
                }
                let key_count = operands[5] as usize;
                if operands.len() != 6 + key_count {
                    return Err("bitcode: malformed exchange keys".to_string());
                }
                program.exchanges.push(BitcodeExchange {
                    kind: operands[0],
                    source_fragment: operands[1],
                    target_fragment: operands[2],
                    source: operands[3],
                    target: operands[4],
                    partition_keys: operands[6..].to_vec(),
                });
            }
            REC_METADATA => {
                let mut cursor = ScalarCursor {
                    operands: &operands,
                    index: 0,
                };
                program.metadata = Some(BitcodeMetadata {
                    catalog_version: decode_string(&mut cursor)?,
                    stats_version: decode_string(&mut cursor)?,
                    plan_hash: decode_string(&mut cursor)?,
                });
                cursor.finish()?;
            }
            REC_ANNOTATION => {
                let mut cursor = ScalarCursor {
                    operands: &operands,
                    index: 0,
                };
                program.annotations.push(BitcodeAnnotation {
                    key: decode_string(&mut cursor)?,
                    value: decode_string(&mut cursor)?,
                });
                cursor.finish()?;
            }
            REC_POLICY => {
                if operands.len() < 6 {
                    return Err("bitcode: malformed policy".to_string());
                }
                let mut cursor = ScalarCursor {
                    operands: &operands,
                    index: 6,
                };
                program.policies.push(BitcodePolicy {
                    policy_id: operands[0],
                    command: operands[1],
                    permissive: operands[2] != 0,
                    uses_barrier: operands[3] != 0,
                    catalog_version: decode_string(&mut cursor)?,
                    table: decode_string(&mut cursor)?,
                    roles: {
                        let count = cursor.next()? as usize;
                        let mut roles = Vec::with_capacity(count);
                        for _ in 0..count {
                            roles.push(decode_string(&mut cursor)?);
                        }
                        roles
                    },
                    using_scalar: (operands[4] != u32::MAX).then_some(operands[4]),
                    check_scalar: (operands[5] != u32::MAX).then_some(operands[5]),
                    members: {
                        let count = cursor.next()? as usize;
                        let mut members = Vec::with_capacity(count);
                        for _ in 0..count {
                            members.push(cursor.next()?);
                        }
                        members
                    },
                });
                cursor.finish()?;
            }
            other => {
                // Forward compatibility: a record this version does not know is
                // skipped, not rejected.  The schema record names its fields.
                let _ = other;
            }
        }
    }
    if let Some(fragment) = current_fragment.take() {
        program.fragments.push(fragment);
    }
    program.validate()?;
    Ok(program)
}

/// Operand names for every record this version writes.  They are stored in the
/// file (REC_SCHEMA) so a reader can interpret fields it did not compile against.
pub fn default_record_schema() -> BTreeMap<u32, Vec<String>> {
    let mut schema = BTreeMap::new();
    schema.insert(
        REC_HEADER,
        vec!["format_version".to_string(), "isa_version".to_string()],
    );
    schema.insert(
        REC_SCHEMA,
        vec!["record".to_string(), "fields".to_string()],
    );
    schema.insert(
        REC_FRAGMENT,
        vec!["fragment".to_string()],
    );
    schema.insert(
        REC_OPERATOR,
        vec![
            "fragment".to_string(),
            "operator".to_string(),
            "opcode".to_string(),
            "inputs".to_string(),
            "outputs".to_string(),
            "payload".to_string(),
            "scalars".to_string(),
        ],
    );
    schema.insert(
        REC_SCALAR,
        vec!["program".to_string()],
    );
    schema.insert(
        REC_EXCHANGE,
        vec![
            "kind".to_string(),
            "source_fragment".to_string(),
            "target_fragment".to_string(),
            "source".to_string(),
            "target".to_string(),
            "partition_keys".to_string(),
        ],
    );
    schema.insert(
        REC_ANNOTATION,
        vec!["key".to_string(), "value".to_string()],
    );
    schema.insert(
        REC_METADATA,
        vec![
            "catalog_version".to_string(),
            "stats_version".to_string(),
            "plan_hash".to_string(),
        ],
    );
    schema.insert(REC_POLICY, vec!["policy".to_string()]);
    schema
}

const TYPE_I64: u32 = 1;
const TYPE_I32: u32 = 2;
const TYPE_BOOL: u32 = 3;
const TYPE_TEXT: u32 = 4;
const TYPE_DECIMAL: u32 = 5;
const TYPE_OTHER: u32 = 6;
const TYPE_TUPLE: u32 = 7;
const TYPE_REL: u32 = 8;

fn encode_rel_type(out: &mut Vec<u32>, rel: &crate::model::RelType) {
    out.push(rel.columns.len() as u32);
    for column in &rel.columns {
        encode_string(out, &column.name);
        out.push(u32::from(column.nullable));
        encode_type(out, &column.ty);
    }
}

fn decode_rel_type(cursor: &mut ScalarCursor) -> Result<crate::model::RelType, String> {
    let count = cursor.next()? as usize;
    let mut columns = Vec::with_capacity(count);
    for _ in 0..count {
        let name = decode_string(cursor)?;
        let nullable = cursor.next()? != 0;
        let ty = decode_type(cursor)?;
        columns.push(crate::model::ColumnType {
            id: None,
            name,
            ty,
            nullable,
        });
    }
    Ok(crate::model::RelType::new(columns))
}

fn encode_type(out: &mut Vec<u32>, ty: &crate::model::Type) {
    use crate::model::Type;
    match ty {
        Type::I64 => out.push(TYPE_I64),
        Type::I32 => out.push(TYPE_I32),
        Type::Bool => out.push(TYPE_BOOL),
        Type::Text => out.push(TYPE_TEXT),
        Type::Decimal { precision, scale } => {
            out.push(TYPE_DECIMAL);
            out.push(precision.map_or(u32::MAX, u32::from));
            out.push(scale.map_or(u32::MAX, |value| value as i32 as u32));
        }
        Type::Other(name) => {
            out.push(TYPE_OTHER);
            encode_string(out, name);
        }
        Type::Tuple(items) => {
            out.push(TYPE_TUPLE);
            out.push(items.len() as u32);
            for item in items {
                encode_type(out, item);
            }
        }
        Type::Rel(rel) => {
            out.push(TYPE_REL);
            encode_rel_type(out, rel);
        }
        other => {
            out.push(TYPE_OTHER);
            encode_string(out, &format!("{other:?}"));
        }
    }
}

fn decode_type(cursor: &mut ScalarCursor) -> Result<crate::model::Type, String> {
    use crate::model::Type;
    match cursor.next()? {
        TYPE_I64 => Ok(Type::I64),
        TYPE_I32 => Ok(Type::I32),
        TYPE_BOOL => Ok(Type::Bool),
        TYPE_TEXT => Ok(Type::Text),
        TYPE_DECIMAL => {
            let precision = cursor.next()?;
            let scale = cursor.next()?;
            Ok(Type::Decimal {
                precision: (precision != u32::MAX).then_some(precision as u8),
                scale: (scale != u32::MAX).then_some(scale as i32 as i8),
            })
        }
        TYPE_OTHER => Ok(Type::Other(decode_string(cursor)?)),
        TYPE_TUPLE => {
            let count = cursor.next()? as usize;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_type(cursor)?);
            }
            Ok(Type::Tuple(items))
        }
        TYPE_REL => Ok(Type::Rel(decode_rel_type(cursor)?)),
        other => Err(format!("bitcode: unknown type tag {other}")),
    }
}

const STEP_COLUMN: u32 = 1;
const STEP_CONST_NULL: u32 = 2;
const STEP_CONST_BOOL: u32 = 3;
const STEP_CONST_INT: u32 = 4;
const STEP_CONST_FLOAT: u32 = 5;
const STEP_CONST_TEXT: u32 = 6;
const STEP_PARAM: u32 = 7;
const STEP_COMPARE: u32 = 8;
const STEP_ARITH: u32 = 9;
const STEP_NOT: u32 = 10;
const STEP_JUMP: u32 = 11;
const STEP_RETURN: u32 = 12;
const STEP_NOP: u32 = 13;
const STEP_AND: u32 = 14;
const STEP_OR: u32 = 15;
const STEP_CAST: u32 = 16;
const STEP_LIKE: u32 = 17;
const STEP_SELECT: u32 = 18;
const STEP_CALL: u32 = 19;
const STEP_CONST_JSON: u32 = 20;
const STEP_CONST_ARRAY: u32 = 21;

fn encode_string(out: &mut Vec<u32>, value: &str) {
    out.push(value.len() as u32);
    out.extend(value.bytes().map(u32::from));
}

fn encode_nested_value(out: &mut Vec<u32>, value: &Value) {
    match value {
        Value::Null => out.push(STEP_CONST_NULL),
        Value::Bool(value) => {
            out.push(STEP_CONST_BOOL);
            out.push(u32::from(*value));
        }
        Value::Int(value) => {
            out.push(STEP_CONST_INT);
            let bits = *value as u64;
            out.push(bits as u32);
            out.push((bits >> 32) as u32);
        }
        Value::Float(value) => {
            out.push(STEP_CONST_FLOAT);
            let bits = value.to_bits();
            out.push(bits as u32);
            out.push((bits >> 32) as u32);
        }
        Value::Text(value) => {
            out.push(STEP_CONST_TEXT);
            encode_string(out, value);
        }
        Value::Json(value) => {
            out.push(STEP_CONST_JSON);
            encode_string(out, value);
        }
        Value::Array(values) => {
            out.push(STEP_CONST_ARRAY);
            out.push(values.len() as u32);
            for value in values {
                encode_nested_value(out, value);
            }
        }
    }
}

fn decode_nested_value(cursor: &mut ScalarCursor) -> Result<Value, String> {
    match cursor.next()? {
        STEP_CONST_NULL => Ok(Value::Null),
        STEP_CONST_BOOL => Ok(Value::Bool(cursor.next()? != 0)),
        STEP_CONST_INT => {
            let lo = cursor.next()? as u64;
            let hi = cursor.next()? as u64;
            Ok(Value::Int((lo | (hi << 32)) as i64))
        }
        STEP_CONST_FLOAT => {
            let lo = cursor.next()? as u64;
            let hi = cursor.next()? as u64;
            Ok(Value::Float(f64::from_bits(lo | (hi << 32))))
        }
        STEP_CONST_TEXT => Ok(Value::Text(decode_string(cursor)?)),
        STEP_CONST_JSON => Ok(Value::Json(decode_string(cursor)?)),
        STEP_CONST_ARRAY => {
            let count = cursor.next()? as usize;
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                values.push(decode_nested_value(cursor)?);
            }
            Ok(Value::Array(values))
        }
        other => Err(format!("bitcode: unknown const tag {other}")),
    }
}

fn decode_string(cursor: &mut ScalarCursor) -> Result<String, String> {
    let len = cursor.next()? as usize;
    let mut bytes = Vec::with_capacity(len);
    for _ in 0..len {
        bytes.push(cursor.next()? as u8);
    }
    String::from_utf8(bytes).map_err(|error| format!("bitcode: invalid string: {error}"))
}

fn encode_scalar_program(program: &ScalarProgram) -> Vec<u32> {
    let mut out = Vec::new();
    out.push(program.param_slots.len() as u32);
    for slot in &program.param_slots {
        out.push(u32::from(*slot));
    }
    out.push(program.steps.len() as u32);
    for step in &program.steps {
        match step {
            ScalarStep::Column(index) => {
                out.push(STEP_COLUMN);
                out.push(*index);
            }
            ScalarStep::Const(Value::Null) => out.push(STEP_CONST_NULL),
            ScalarStep::Const(Value::Bool(value)) => {
                out.push(STEP_CONST_BOOL);
                out.push(u32::from(*value));
            }
            ScalarStep::Const(Value::Int(value)) => {
                out.push(STEP_CONST_INT);
                let bits = *value as u64;
                out.push(bits as u32);
                out.push((bits >> 32) as u32);
            }
            ScalarStep::Const(Value::Float(value)) => {
                out.push(STEP_CONST_FLOAT);
                let bits = value.to_bits();
                out.push(bits as u32);
                out.push((bits >> 32) as u32);
            }
            ScalarStep::Const(Value::Text(value)) => {
                out.push(STEP_CONST_TEXT);
                out.push(value.len() as u32);
                out.extend(value.bytes().map(u32::from));
            }
            ScalarStep::Const(value @ Value::Json(_))
            | ScalarStep::Const(value @ Value::Array(_)) => {
                encode_nested_value(&mut out, value);
            }
            ScalarStep::Param(slot) => {
                out.push(STEP_PARAM);
                out.push(u32::from(*slot));
            }
            ScalarStep::Compare(op) => {
                out.push(STEP_COMPARE);
                out.push(match op {
                    CompareOp::Eq => 0,
                    CompareOp::Ne => 1,
                    CompareOp::Lt => 2,
                    CompareOp::Le => 3,
                    CompareOp::Gt => 4,
                    CompareOp::Ge => 5,
                });
            }
            ScalarStep::Arith(op) => {
                out.push(STEP_ARITH);
                out.push(match op {
                    ArithOp::Add => 0,
                    ArithOp::Sub => 1,
                    ArithOp::Mul => 2,
                    ArithOp::Div => 3,
                    ArithOp::Mod => 4,
                });
            }
            ScalarStep::Not => out.push(STEP_NOT),
            ScalarStep::JumpIfNotTrue(target) => {
                out.push(STEP_JUMP);
                out.push(*target);
            }
            ScalarStep::Cast(kind) => {
                out.push(STEP_CAST);
                out.push(match kind {
                    crate::scalar::CastKind::IntToFloat => 0,
                    crate::scalar::CastKind::FloatToInt => 1,
                    crate::scalar::CastKind::IntToText => 2,
                    crate::scalar::CastKind::TextToInt => 3,
                });
            }
            ScalarStep::Like { negated, escape } => {
                out.push(STEP_LIKE);
                out.push(u32::from(*negated));
                out.push(escape.map_or(0, |ch| ch as u32));
            }
            ScalarStep::Select => out.push(STEP_SELECT),
            ScalarStep::Call { name, argc } => {
                out.push(STEP_CALL);
                out.push(u32::from(*argc));
                out.push(name.chars().count() as u32);
                out.extend(name.chars().map(|ch| ch as u32));
            }
            ScalarStep::Nop => out.push(STEP_NOP),
            ScalarStep::And => out.push(STEP_AND),
            ScalarStep::Or => out.push(STEP_OR),
            ScalarStep::Return => out.push(STEP_RETURN),
        }
    }
    out
}

struct ScalarCursor<'a> {
    operands: &'a [u32],
    index: usize,
}

impl<'a> ScalarCursor<'a> {
    fn next(&mut self) -> Result<u32, String> {
        let value = self
            .operands
            .get(self.index)
            .copied()
            .ok_or_else(|| "bitcode: truncated scalar program".to_string())?;
        self.index += 1;
        Ok(value)
    }

    fn finish(self) -> Result<(), String> {
        if self.index == self.operands.len() {
            Ok(())
        } else {
            Err("bitcode: trailing scalar operands".to_string())
        }
    }
}

fn decode_scalar_program(operands: &[u32]) -> Result<ScalarProgram, String> {
    let mut cursor = ScalarCursor { operands, index: 0 };
    let param_count = cursor.next()? as usize;
    let mut param_slots = Vec::with_capacity(param_count);
    for _ in 0..param_count {
        param_slots.push(cursor.next()? as u16);
    }
    let step_count = cursor.next()? as usize;
    let mut steps = Vec::with_capacity(step_count);
    for _ in 0..step_count {
        let opcode = cursor.next()?;
        let step = match opcode {
            STEP_LIKE => {
                let negated = cursor.next()? != 0;
                let escape = match cursor.next()? {
                    0 => None,
                    value => char::from_u32(value),
                };
                ScalarStep::Like { negated, escape }
            }
            STEP_SELECT => ScalarStep::Select,
            STEP_CALL => {
                let argc = cursor.next()?;
                let len = cursor.next()? as usize;
                let mut name = String::new();
                for _ in 0..len {
                    let ch = char::from_u32(cursor.next()?)
                        .ok_or_else(|| "bitcode: invalid function name".to_string())?;
                    name.push(ch);
                }
                ScalarStep::Call {
                    name,
                    argc: argc as u16,
                }
            }
            STEP_COLUMN => ScalarStep::Column(cursor.next()?),
            STEP_CONST_NULL => ScalarStep::Const(Value::Null),
            STEP_CONST_BOOL => ScalarStep::Const(Value::Bool(cursor.next()? != 0)),
            STEP_CONST_INT => {
                let low = cursor.next()? as u64;
                let high = cursor.next()? as u64;
                ScalarStep::Const(Value::Int((high << 32 | low) as i64))
            }
            STEP_CONST_FLOAT => {
                let low = cursor.next()? as u64;
                let high = cursor.next()? as u64;
                ScalarStep::Const(Value::Float(f64::from_bits(high << 32 | low)))
            }
            STEP_CONST_TEXT => {
                let len = cursor.next()? as usize;
                let mut bytes = Vec::with_capacity(len);
                for _ in 0..len {
                    bytes.push(cursor.next()? as u8);
                }
                ScalarStep::Const(Value::Text(
                    String::from_utf8(bytes)
                        .map_err(|error| format!("bitcode: invalid scalar text: {error}"))?,
                ))
            }
            STEP_CONST_JSON => ScalarStep::Const(Value::Json(decode_string(&mut cursor)?)),
            STEP_CONST_ARRAY => {
                let count = cursor.next()? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(decode_nested_value(&mut cursor)?);
                }
                ScalarStep::Const(Value::Array(values))
            }
            STEP_PARAM => ScalarStep::Param(cursor.next()? as u16),
            STEP_COMPARE => ScalarStep::Compare(match cursor.next()? {
                0 => CompareOp::Eq,
                1 => CompareOp::Ne,
                2 => CompareOp::Lt,
                3 => CompareOp::Le,
                4 => CompareOp::Gt,
                5 => CompareOp::Ge,
                other => return Err(format!("bitcode: unknown compare op {other}")),
            }),
            STEP_ARITH => ScalarStep::Arith(match cursor.next()? {
                0 => ArithOp::Add,
                1 => ArithOp::Sub,
                2 => ArithOp::Mul,
                3 => ArithOp::Div,
                4 => ArithOp::Mod,
                other => return Err(format!("bitcode: unknown arith op {other}")),
            }),
            STEP_NOT => ScalarStep::Not,
            STEP_JUMP => ScalarStep::JumpIfNotTrue(cursor.next()?),
            STEP_CAST => ScalarStep::Cast(match cursor.next()? {
                0 => crate::scalar::CastKind::IntToFloat,
                1 => crate::scalar::CastKind::FloatToInt,
                2 => crate::scalar::CastKind::IntToText,
                3 => crate::scalar::CastKind::TextToInt,
                other => return Err(format!("bitcode: unknown cast {other}")),
            }),
            STEP_NOP => ScalarStep::Nop,
            STEP_AND => ScalarStep::And,
            STEP_OR => ScalarStep::Or,
            STEP_RETURN => ScalarStep::Return,
            other => return Err(format!("bitcode: unknown scalar step {other}")),
        };
        steps.push(step);
    }
    cursor.finish()?;
    Ok(ScalarProgram {
        steps,
        param_slots,
        result_type: None,
    })
}