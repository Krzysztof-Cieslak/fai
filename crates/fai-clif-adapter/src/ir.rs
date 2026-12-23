//! Private batch format. Block-local values are numbered in definition order,
//! starting at zero with the block's parameters. Branches pass all live values.

use serde::{Deserialize, Serialize};

pub(crate) const VERSION: u32 = 1;

/// The machine types and relocation widths are fixed to the supported 64-bit
/// little-endian hosts. A batch is always compiled on its target machine.
pub(crate) fn native_target(name: &str) -> bool {
    matches!(
        name,
        "x86_64-unknown-linux-gnu"
            | "aarch64-unknown-linux-gnu"
            | "x86_64-apple-darwin"
            | "aarch64-apple-darwin"
            | "x86_64-pc-windows-msvc"
            | "aarch64-pc-windows-msvc"
    ) && name == target_lexicon::HOST.to_string()
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Ty {
    I8,
    I16,
    I32,
    I64,
    F64,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Signature {
    pub name: String,
    pub params: Vec<Ty>,
    pub returns: Vec<Ty>,
    /// Explicit private Cranelift calling convention. Foreign and indirect
    /// calls keep the host convention.
    #[serde(default)]
    pub tail: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Batch {
    pub version: u32,
    pub target: String,
    pub settings: Settings,
    pub imports: Vec<Signature>,
    pub data_imports: Vec<String>,
    pub data: Vec<Data>,
    pub functions: Vec<Function>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Settings {
    pub opt_level: String,
    pub pic: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Data {
    pub name: String,
    pub export: bool,
    pub writable: bool,
    pub align: u64,
    pub bytes: Vec<u8>,
    pub relocations: Vec<(u32, String)>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Function {
    pub signature: Signature,
    pub export: bool,
    pub slots: Vec<u32>,
    pub blocks: Vec<Block>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Block {
    pub params: Vec<Ty>,
    pub ops: Vec<Op>,
    pub exit: Exit,
}

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Binary {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Ushr,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Ult,
}

/// Constant-right-operand forms emitted directly by the instruction selector.
#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Immediate {
    Add,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Ushr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Op {
    Cold,
    Const(Ty, i64),
    Bin(Binary, usize, usize),
    Imm(Immediate, usize, i64),
    Select(usize, usize, usize),
    AddOverflow(usize, usize),
    SubOverflow(usize, usize),
    SignedToFloat(usize),
    TruncateSigned(usize),
    SquareRoot(usize),
    ExtendByte(usize),
    Load(Ty, usize, i32),
    Readonly(usize, i32),
    LoadByte(usize, i32),
    AtomicLoad(usize),
    Store(usize, usize, i32),
    StoreInBounds(usize, usize, i32),
    StackStore(usize, usize, i32),
    Stack(usize),
    Address(String),
    Call(String, Vec<usize>),
    Indirect(usize, Vec<Ty>, Vec<Ty>, Vec<usize>),
    Bitcast(Ty, usize),
}

pub(crate) type Edge = (usize, Vec<usize>);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Exit {
    Jump(Edge),
    Branch(usize, Edge, Edge),
    Return(Vec<usize>),
    Trap,
}

#[derive(Debug, Serialize)]
pub(crate) struct Fault {
    pub message: String,
    pub function: Option<String>,
    pub block: Option<usize>,
    pub operation: Option<usize>,
}

impl Fault {
    pub(crate) fn new(message: impl ToString) -> Self {
        Self { message: message.to_string(), function: None, block: None, operation: None }
    }

    pub(crate) fn at(mut self, name: &str) -> Self {
        self.function = Some(name.into());
        self
    }

    pub(crate) fn in_block(mut self, block: usize, operation: usize) -> Self {
        self.block = Some(block);
        self.operation = Some(operation);
        self
    }
}

pub(crate) type Result<T> = std::result::Result<T, Fault>;
