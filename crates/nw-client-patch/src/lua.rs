// SPDX-License-Identifier: GPL-3.0-or-later
//! Compiled Lua 5.1 scripts (`.luac`) as the client ships them: up to 8 bytes of prefix
//! (the game's are `04 00`), the standard 12-byte header (little-endian, 4-byte int, 8-byte
//! size_t, 4-byte instructions, 8-byte doubles), then the main function.
//!
//! A `lua_function` edit replaces one function with our own code, written in the same notation
//! the disassembler prints ([`disassemble`]) and turned into bytecode by [`assemble`]. The new
//! function keeps the old one's parameters, vararg flag and upvalue count, so the closure that
//! creates it stays valid; it may not create closures of its own.

const SIGNATURE: &[u8; 4] = b"\x1bLua";
const HEADER: [u8; 12] = [0x1b, b'L', b'u', b'a', 0x51, 0, 1, 4, 8, 4, 8, 0];
const MAX_PREFIX: usize = 8;
const MAX_DEPTH: usize = 200;
const MAX_COUNT: usize = 1 << 20;
const RK_CONSTANT: u32 = 256;
const MAX_RK_CONSTANT: usize = 255;
const MAX_BX: u32 = (1 << 18) - 1;
const SBX_BIAS: i64 = 131_071;
const MAX_A: u32 = 255;
const MAX_BC: u32 = 511;
const MAIN: &str = "main";

const TNIL: u8 = 0;
const TBOOLEAN: u8 = 1;
const TNUMBER: u8 = 3;
const TSTRING: u8 = 4;

/// Why a script cannot be read or an edit made.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LuaError {
    /// Not a Lua 5.1 script in the client's layout.
    #[error("not a compiled Lua 5.1 script: {0}")]
    Format(String),
    /// The function path names no function.
    #[error("no function `{0}`")]
    NoFunction(String),
    /// The function is not the one the edit was made for.
    #[error("function `{function}` has SHA-256 {found}, expected {expected}")]
    Changed {
        /// Path.
        function: String,
        /// Hash in the file.
        found: String,
        /// Hash in the edit.
        expected: String,
    },
    /// Our code does not assemble.
    #[error("line {line}: {reason}")]
    Assemble {
        /// 1-based line of the code.
        line: usize,
        /// What is wrong.
        reason: String,
    },
    /// Our code does not fit the function it replaces.
    #[error("the new code does not fit `{function}`: {reason}")]
    Fit {
        /// Path.
        function: String,
        /// What is wrong.
        reason: String,
    },
}

/// One constant.
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    /// `nil`.
    Nil,
    /// `true` / `false`.
    Bool(bool),
    /// A number (IEEE double bits).
    Number(u64),
    /// A string, without the trailing zero byte.
    Str(Vec<u8>),
}

/// One function prototype.
#[derive(Debug, Clone, PartialEq)]
pub struct Proto {
    /// Source name (`None` when stripped).
    pub source: Option<Vec<u8>>,
    /// First line.
    pub line_defined: i32,
    /// Last line.
    pub last_line_defined: i32,
    /// Upvalue count.
    pub upvalues: u8,
    /// Parameter count.
    pub params: u8,
    /// Vararg flags.
    pub vararg: u8,
    /// Registers used.
    pub max_stack: u8,
    /// Instructions.
    pub code: Vec<u32>,
    /// Constants.
    pub constants: Vec<Constant>,
    /// Nested functions.
    pub protos: Vec<Proto>,
    /// Line of each instruction (debug).
    pub line_info: Vec<i32>,
    /// Local variables (debug): name, first and last instruction.
    pub locals: Vec<(Option<Vec<u8>>, i32, i32)>,
    /// Upvalue names (debug).
    pub upvalue_names: Vec<Option<Vec<u8>>>,
}

/// A whole script.
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    /// Bytes before the Lua signature, kept as they are.
    pub prefix: Vec<u8>,
    /// The main function.
    pub main: Proto,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], LuaError> {
        let end = self
            .at
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| LuaError::Format(format!("truncated at byte {}", self.at)))?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, LuaError> {
        Ok(self.take(1)?[0])
    }

    fn i32(&mut self) -> Result<i32, LuaError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, LuaError> {
        let b: [u8; 8] = self.take(8)?.try_into().expect("8 bytes");
        Ok(u64::from_le_bytes(b))
    }

    fn count(&mut self) -> Result<usize, LuaError> {
        let n = self.i32()?;
        usize::try_from(n)
            .ok()
            .filter(|&n| n <= MAX_COUNT)
            .ok_or_else(|| LuaError::Format(format!("bad count {n}")))
    }

    fn string(&mut self) -> Result<Option<Vec<u8>>, LuaError> {
        let len = self.u64()?;
        if len == 0 {
            return Ok(None);
        }
        let len = usize::try_from(len)
            .ok()
            .filter(|&n| n <= self.bytes.len())
            .ok_or_else(|| LuaError::Format("bad string length".into()))?;
        let raw = self.take(len)?;
        match raw.split_last() {
            Some((&0, text)) => Ok(Some(text.to_vec())),
            _ => Err(LuaError::Format("string without its zero byte".into())),
        }
    }

    fn proto(&mut self, depth: usize) -> Result<Proto, LuaError> {
        if depth > MAX_DEPTH {
            return Err(LuaError::Format("functions nest too deep".into()));
        }
        let source = self.string()?;
        let line_defined = self.i32()?;
        let last_line_defined = self.i32()?;
        let upvalues = self.u8()?;
        let params = self.u8()?;
        let vararg = self.u8()?;
        let max_stack = self.u8()?;
        let code = (0..self.count()?)
            .map(|_| self.i32().map(|v| v as u32))
            .collect::<Result<_, _>>()?;
        let constants = (0..self.count()?)
            .map(|_| -> Result<Constant, LuaError> {
                Ok(match self.u8()? {
                    TNIL => Constant::Nil,
                    TBOOLEAN => Constant::Bool(self.u8()? != 0),
                    TNUMBER => Constant::Number(self.u64()?),
                    TSTRING => Constant::Str(self.string()?.unwrap_or_default()),
                    other => return Err(LuaError::Format(format!("constant type {other}"))),
                })
            })
            .collect::<Result<_, _>>()?;
        let protos = (0..self.count()?)
            .map(|_| self.proto(depth + 1))
            .collect::<Result<_, _>>()?;
        let line_info = (0..self.count()?)
            .map(|_| self.i32())
            .collect::<Result<_, _>>()?;
        let locals = (0..self.count()?)
            .map(|_| -> Result<_, LuaError> { Ok((self.string()?, self.i32()?, self.i32()?)) })
            .collect::<Result<_, LuaError>>()?;
        let upvalue_names = (0..self.count()?)
            .map(|_| self.string())
            .collect::<Result<_, _>>()?;
        Ok(Proto {
            source,
            line_defined,
            last_line_defined,
            upvalues,
            params,
            vararg,
            max_stack,
            code,
            constants,
            protos,
            line_info,
            locals,
            upvalue_names,
        })
    }
}

/// Reads a script.
pub fn parse(bytes: &[u8]) -> Result<Script, LuaError> {
    let start = bytes
        .windows(SIGNATURE.len())
        .take(MAX_PREFIX + 1)
        .position(|w| w == SIGNATURE)
        .ok_or_else(|| LuaError::Format("no Lua signature".into()))?;
    if bytes.get(start..start + HEADER.len()) != Some(&HEADER[..]) {
        return Err(LuaError::Format(
            "header is not the client's Lua 5.1 header".into(),
        ));
    }
    let mut reader = Reader {
        bytes,
        at: start + HEADER.len(),
    };
    let main = reader.proto(0)?;
    if reader.at != bytes.len() {
        return Err(LuaError::Format("bytes after the main function".into()));
    }
    Ok(Script {
        prefix: bytes[..start].to_vec(),
        main,
    })
}

/// Writes a script back.
pub fn write(script: &Script) -> Vec<u8> {
    let mut out = script.prefix.clone();
    out.extend_from_slice(&HEADER);
    write_proto(&script.main, &mut out);
    out
}

fn put_string(out: &mut Vec<u8>, text: Option<&[u8]>) {
    match text {
        None => out.extend_from_slice(&0u64.to_le_bytes()),
        Some(text) => {
            out.extend_from_slice(&(text.len() as u64 + 1).to_le_bytes());
            out.extend_from_slice(text);
            out.push(0);
        }
    }
}

fn put_count(out: &mut Vec<u8>, count: usize) {
    out.extend_from_slice(&(count as i32).to_le_bytes());
}

/// Writes one function as it is stored in a script.
pub fn write_proto(proto: &Proto, out: &mut Vec<u8>) {
    put_string(out, proto.source.as_deref());
    out.extend_from_slice(&proto.line_defined.to_le_bytes());
    out.extend_from_slice(&proto.last_line_defined.to_le_bytes());
    out.extend_from_slice(&[proto.upvalues, proto.params, proto.vararg, proto.max_stack]);
    put_count(out, proto.code.len());
    for op in &proto.code {
        out.extend_from_slice(&op.to_le_bytes());
    }
    put_count(out, proto.constants.len());
    for constant in &proto.constants {
        match constant {
            Constant::Nil => out.push(TNIL),
            Constant::Bool(value) => out.extend_from_slice(&[TBOOLEAN, u8::from(*value)]),
            Constant::Number(bits) => {
                out.push(TNUMBER);
                out.extend_from_slice(&bits.to_le_bytes());
            }
            Constant::Str(text) => {
                out.push(TSTRING);
                put_string(out, Some(text));
            }
        }
    }
    put_count(out, proto.protos.len());
    for nested in &proto.protos {
        write_proto(nested, out);
    }
    put_count(out, proto.line_info.len());
    for line in &proto.line_info {
        out.extend_from_slice(&line.to_le_bytes());
    }
    put_count(out, proto.locals.len());
    for (name, first, last) in &proto.locals {
        put_string(out, name.as_deref());
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&last.to_le_bytes());
    }
    put_count(out, proto.upvalue_names.len());
    for name in &proto.upvalue_names {
        put_string(out, name.as_deref());
    }
}

/// SHA-256 of one function as stored (with its nested functions).
pub fn proto_sha256(proto: &Proto) -> String {
    let mut bytes = Vec::new();
    write_proto(proto, &mut bytes);
    crate::sha256_hex(&bytes)
}

/// The nested-function indexes of a path such as `main/20/3`.
pub fn function_path(path: &str) -> Option<Vec<usize>> {
    let mut parts = path.split('/');
    if parts.next()? != MAIN {
        return None;
    }
    parts
        .map(|part| {
            (!part.is_empty() && part.len() <= 6 && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse().ok())
                .flatten()
        })
        .collect()
}

/// The function at `path`.
pub fn function<'a>(script: &'a Script, path: &str) -> Result<&'a Proto, LuaError> {
    let indexes = function_path(path).ok_or_else(|| LuaError::NoFunction(path.to_owned()))?;
    indexes.iter().try_fold(&script.main, |proto, index| {
        proto
            .protos
            .get(*index)
            .ok_or_else(|| LuaError::NoFunction(path.to_owned()))
    })
}

fn function_mut<'a>(script: &'a mut Script, path: &str) -> Result<&'a mut Proto, LuaError> {
    let indexes = function_path(path).ok_or_else(|| LuaError::NoFunction(path.to_owned()))?;
    indexes.iter().try_fold(&mut script.main, |proto, index| {
        proto
            .protos
            .get_mut(*index)
            .ok_or_else(|| LuaError::NoFunction(path.to_owned()))
    })
}

/// Replaces the function at `path` (whose hash must be `sha256`) with `code`.
pub fn replace_function(
    bytes: &[u8],
    path: &str,
    sha256: &str,
    max_stack: u8,
    code: &[String],
) -> Result<Vec<u8>, LuaError> {
    let mut script = parse(bytes)?;
    let old = function(&script, path)?;
    let found = proto_sha256(old);
    if found != sha256 {
        return Err(LuaError::Changed {
            function: path.to_owned(),
            found,
            expected: sha256.to_owned(),
        });
    }
    let (instructions, constants) = assemble(code)?;
    let fit = |reason: String| LuaError::Fit {
        function: path.to_owned(),
        reason,
    };
    check_fit(&instructions, &constants, max_stack, old).map_err(fit)?;
    let new = Proto {
        source: None,
        line_defined: old.line_defined,
        last_line_defined: old.last_line_defined,
        upvalues: old.upvalues,
        params: old.params,
        vararg: old.vararg,
        max_stack,
        code: instructions,
        constants,
        protos: Vec::new(),
        line_info: Vec::new(),
        locals: Vec::new(),
        upvalue_names: Vec::new(),
    };
    *function_mut(&mut script, path)? = new.clone();
    let out = write(&script);
    let back = parse(&out)?;
    if function(&back, path)? != &new {
        return Err(LuaError::Format(
            "the edited script does not read back".into(),
        ));
    }
    Ok(out)
}

/// Operand layouts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// A B C; each of B and C is a register/number, or a constant (RK) when `rk` says so.
    Abc {
        b_rk: bool,
        c_rk: bool,
        b_used: bool,
        c_used: bool,
    },
    /// A Bx (Bx a constant when `constant`).
    Abx { constant: bool },
    /// A sBx (a jump).
    Asbx,
}

const fn abc(b_rk: bool, c_rk: bool, b_used: bool, c_used: bool) -> Mode {
    Mode::Abc {
        b_rk,
        c_rk,
        b_used,
        c_used,
    }
}

/// The Lua 5.1 instruction set, in opcode order.
const OPS: [(&str, Mode); 38] = [
    ("MOVE", abc(false, false, true, false)),
    ("LOADK", Mode::Abx { constant: true }),
    ("LOADBOOL", abc(false, false, true, true)),
    ("LOADNIL", abc(false, false, true, false)),
    ("GETUPVAL", abc(false, false, true, false)),
    ("GETGLOBAL", Mode::Abx { constant: true }),
    ("GETTABLE", abc(false, true, true, true)),
    ("SETGLOBAL", Mode::Abx { constant: true }),
    ("SETUPVAL", abc(false, false, true, false)),
    ("SETTABLE", abc(true, true, true, true)),
    ("NEWTABLE", abc(false, false, true, true)),
    ("SELF", abc(false, true, true, true)),
    ("ADD", abc(true, true, true, true)),
    ("SUB", abc(true, true, true, true)),
    ("MUL", abc(true, true, true, true)),
    ("DIV", abc(true, true, true, true)),
    ("MOD", abc(true, true, true, true)),
    ("POW", abc(true, true, true, true)),
    ("UNM", abc(false, false, true, false)),
    ("NOT", abc(false, false, true, false)),
    ("LEN", abc(false, false, true, false)),
    ("CONCAT", abc(false, false, true, true)),
    ("JMP", Mode::Asbx),
    ("EQ", abc(true, true, true, true)),
    ("LT", abc(true, true, true, true)),
    ("LE", abc(true, true, true, true)),
    ("TEST", abc(false, false, false, true)),
    ("TESTSET", abc(false, false, true, true)),
    ("CALL", abc(false, false, true, true)),
    ("TAILCALL", abc(false, false, true, true)),
    ("RETURN", abc(false, false, true, false)),
    ("FORLOOP", Mode::Asbx),
    ("FORPREP", Mode::Asbx),
    ("TFORLOOP", abc(false, false, false, true)),
    ("SETLIST", abc(false, false, true, true)),
    ("CLOSE", abc(false, false, false, false)),
    ("CLOSURE", Mode::Abx { constant: false }),
    ("VARARG", abc(false, false, true, false)),
];
const OP_CLOSURE: u32 = 36;
const OP_RETURN: u32 = 30;
const OP_JMP: u32 = 22;
const OP_GETUPVAL: u32 = 4;
const OP_SETUPVAL: u32 = 8;
const OP_FORLOOP: u32 = 31;
const OP_FORPREP: u32 = 32;

fn encode_abc(op: u32, a: u32, b: u32, c: u32) -> u32 {
    op | (a << 6) | (c << 14) | (b << 23)
}

fn encode_abx(op: u32, a: u32, bx: u32) -> u32 {
    op | (a << 6) | (bx << 14)
}

/// Field values of an instruction: op, A, B, C, Bx, sBx.
fn decode(word: u32) -> (u32, u32, u32, u32, u32, i64) {
    let bx = word >> 14;
    (
        word & 0x3F,
        (word >> 6) & 0xFF,
        word >> 23,
        (word >> 14) & 0x1FF,
        bx,
        i64::from(bx) - SBX_BIAS,
    )
}

/// One operand as written.
enum Operand {
    Int(i64),
    Constant(Constant),
}

fn parse_operands(text: &str) -> Result<Vec<Operand>, String> {
    let mut out = Vec::new();
    let mut chars = text.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '\'' {
            chars.next();
            let mut value = String::new();
            loop {
                match chars.next() {
                    None => return Err("unclosed string".into()),
                    Some('\'') => break,
                    Some('\\') => match chars.next() {
                        Some('n') => value.push('\n'),
                        Some('t') => value.push('\t'),
                        Some('\\') => value.push('\\'),
                        Some('\'') => value.push('\''),
                        other => return Err(format!("unknown escape {other:?}")),
                    },
                    Some(other) => value.push(other),
                }
            }
            out.push(Operand::Constant(Constant::Str(value.into_bytes())));
            continue;
        }
        let token: String = std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace())).collect();
        let operand = match token.as_str() {
            "nil" => Operand::Constant(Constant::Nil),
            "true" => Operand::Constant(Constant::Bool(true)),
            "false" => Operand::Constant(Constant::Bool(false)),
            _ => {
                if let Some(number) = token.strip_prefix('#') {
                    let value: f64 = number
                        .parse()
                        .map_err(|_| format!("bad number `{token}`"))?;
                    if !value.is_finite() {
                        return Err(format!("bad number `{token}`"));
                    }
                    Operand::Constant(Constant::Number(value.to_bits()))
                } else {
                    Operand::Int(
                        token
                            .parse()
                            .map_err(|_| format!("bad operand `{token}`"))?,
                    )
                }
            }
        };
        out.push(operand);
    }
    Ok(out)
}

/// Assembles our code: one instruction per line, `OP a b c`. Operands are numbers, or constants:
/// `'text'` (escapes `\n \t \\ \'`), `#1.5`, `nil`, `true`, `false`. A constant goes where Lua
/// allows one (RK operands, and Bx of `LOADK`, `GETGLOBAL`, `SETGLOBAL`). Empty lines and lines
/// starting with `--` are skipped.
pub fn assemble(code: &[String]) -> Result<(Vec<u32>, Vec<Constant>), LuaError> {
    let mut instructions = Vec::new();
    let mut constants: Vec<Constant> = Vec::new();
    for (index, line) in code.iter().enumerate() {
        let error = |reason: String| LuaError::Assemble {
            line: index + 1,
            reason,
        };
        let text = line.trim();
        if text.is_empty() || text.starts_with("--") {
            continue;
        }
        let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let (op, mode) = OPS
            .iter()
            .enumerate()
            .find(|(_, (op_name, _))| op_name.eq_ignore_ascii_case(name))
            .map(|(op, (_, mode))| (op as u32, *mode))
            .ok_or_else(|| error(format!("unknown instruction `{name}`")))?;
        if op == OP_CLOSURE {
            return Err(error("CLOSURE is not allowed".into()));
        }
        let operands = parse_operands(rest).map_err(error)?;
        let mut constant_index = |constant: Constant| -> usize {
            if let Some(at) = constants.iter().position(|c| *c == constant) {
                at
            } else {
                constants.push(constant);
                constants.len() - 1
            }
        };
        let int = |operand: &Operand, max: u32, what: &str| -> Result<u32, LuaError> {
            match operand {
                Operand::Int(value) => u32::try_from(*value)
                    .ok()
                    .filter(|v| *v <= max)
                    .ok_or_else(|| error(format!("{what} {value} out of range"))),
                Operand::Constant(_) => Err(error(format!("{what} cannot be a constant"))),
            }
        };
        let word = match mode {
            Mode::Abc {
                b_rk,
                c_rk,
                b_used,
                c_used,
            } => {
                let wanted = 1 + usize::from(b_used) + usize::from(c_used);
                if operands.len() < 1 + usize::from(b_used) || operands.len() > wanted {
                    return Err(error(format!("{name} takes {wanted} operands")));
                }
                let a = int(&operands[0], MAX_A, "A")?;
                let mut rk = |operand: Option<&Operand>, allowed: bool, what: &str| match operand {
                    None => Ok(0),
                    Some(Operand::Constant(constant)) if allowed => {
                        let at = constant_index(constant.clone());
                        if at > MAX_RK_CONSTANT {
                            return Err(error("too many constants for an RK operand".into()));
                        }
                        Ok(RK_CONSTANT + at as u32)
                    }
                    Some(other) => int(
                        other,
                        if allowed {
                            MAX_RK_CONSTANT as u32
                        } else {
                            MAX_BC
                        },
                        what,
                    ),
                };
                let b = rk(operands.get(1).filter(|_| b_used), b_rk, "B")?;
                let c_operand = if b_used {
                    operands.get(2)
                } else {
                    operands.get(1)
                };
                let c = rk(c_operand.filter(|_| c_used), c_rk, "C")?;
                encode_abc(op, a, b, c)
            }
            Mode::Abx { constant } => {
                if operands.len() != 2 {
                    return Err(error(format!("{name} takes 2 operands")));
                }
                let a = int(&operands[0], MAX_A, "A")?;
                let bx = match &operands[1] {
                    Operand::Constant(c) if constant => constant_index(c.clone()) as u32,
                    other => int(other, MAX_BX, "Bx")?,
                };
                if bx > MAX_BX {
                    return Err(error("too many constants".into()));
                }
                encode_abx(op, a, bx)
            }
            Mode::Asbx => {
                let (a, offset) = match operands.as_slice() {
                    [Operand::Int(offset)] if op == OP_JMP => (0, *offset),
                    [a, Operand::Int(offset)] => (int(a, MAX_A, "A")?, *offset),
                    _ => return Err(error(format!("{name} takes A and a jump offset"))),
                };
                let bx = u32::try_from(offset + SBX_BIAS)
                    .ok()
                    .filter(|v| *v <= MAX_BX)
                    .ok_or_else(|| error("jump out of range".into()))?;
                encode_abx(op, a, bx)
            }
        };
        instructions.push(word);
    }
    Ok((instructions, constants))
}

/// Checks registers, jumps, upvalues and the final `RETURN` against the function replaced.
fn check_fit(
    code: &[u32],
    constants: &[Constant],
    max_stack: u8,
    old: &Proto,
) -> Result<(), String> {
    if max_stack < old.params.max(2) {
        return Err(format!(
            "max_stack {max_stack} is below the {} parameters",
            old.params
        ));
    }
    let Some(last) = code.last() else {
        return Err("no instructions".into());
    };
    if decode(*last).0 != OP_RETURN {
        return Err("the last instruction must be RETURN".into());
    }
    for (at, word) in code.iter().enumerate() {
        let (op, a, b, _, bx, sbx) = decode(*word);
        if a >= u32::from(max_stack) && op != OP_JMP {
            return Err(format!("instruction {at}: register {a} is past max_stack"));
        }
        if matches!(op, OP_GETUPVAL | OP_SETUPVAL) && b >= u32::from(old.upvalues) {
            return Err(format!("instruction {at}: upvalue {b} does not exist"));
        }
        if matches!(op, OP_JMP | OP_FORLOOP | OP_FORPREP) {
            let target = at as i64 + 1 + sbx;
            if target < 0 || target >= code.len() as i64 {
                return Err(format!("instruction {at}: jump leaves the function"));
            }
        }
        if let Some((_, Mode::Abx { constant: true })) = OPS.get(op as usize)
            && bx as usize >= constants.len()
        {
            return Err(format!("instruction {at}: constant {bx} does not exist"));
        }
    }
    Ok(())
}

fn constant_text(constant: &Constant) -> String {
    match constant {
        Constant::Nil => "nil".into(),
        Constant::Bool(value) => value.to_string(),
        Constant::Number(bits) => format!("#{}", f64::from_bits(*bits)),
        Constant::Str(text) => {
            let mut out = String::from("'");
            for c in String::from_utf8_lossy(text).chars() {
                match c {
                    '\n' => out.push_str("\\n"),
                    '\t' => out.push_str("\\t"),
                    '\\' => out.push_str("\\\\"),
                    '\'' => out.push_str("\\'"),
                    _ => out.push(c),
                }
            }
            out.push('\'');
            out
        }
    }
}

/// One function as text, in the notation [`assemble`] reads (nested functions not included).
pub fn disassemble(proto: &Proto) -> Vec<String> {
    let rk = |value: u32| {
        if value >= RK_CONSTANT {
            proto
                .constants
                .get((value - RK_CONSTANT) as usize)
                .map_or_else(|| format!("K{}", value - RK_CONSTANT), constant_text)
        } else {
            value.to_string()
        }
    };
    proto
        .code
        .iter()
        .map(|word| {
            let (op, a, b, c, bx, sbx) = decode(*word);
            let Some((name, mode)) = OPS.get(op as usize) else {
                return format!("-- unknown opcode {op}");
            };
            match mode {
                Mode::Abc {
                    b_rk,
                    c_rk,
                    b_used,
                    c_used,
                } => {
                    let mut parts = vec![name.to_string(), a.to_string()];
                    if *b_used {
                        parts.push(if *b_rk { rk(b) } else { b.to_string() });
                    }
                    if *c_used {
                        parts.push(if *c_rk { rk(c) } else { c.to_string() });
                    }
                    parts.join(" ")
                }
                Mode::Abx { constant } => {
                    let operand = if *constant {
                        proto
                            .constants
                            .get(bx as usize)
                            .map_or_else(|| bx.to_string(), constant_text)
                    } else {
                        bx.to_string()
                    };
                    format!("{name} {a} {operand}")
                }
                Mode::Asbx if op == OP_JMP => format!("{name} {sbx}"),
                Mode::Asbx => format!("{name} {a} {sbx}"),
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn lines(code: &str) -> Vec<String> {
        code.lines().map(str::to_owned).collect()
    }

    fn proto(code: &str, params: u8, upvalues: u8, protos: Vec<Proto>) -> Proto {
        let (code, constants) = assemble(&lines(code)).expect("assembled");
        Proto {
            source: None,
            line_defined: 0,
            last_line_defined: 0,
            upvalues,
            params,
            vararg: 0,
            max_stack: 4,
            code,
            constants,
            protos,
            line_info: Vec::new(),
            locals: Vec::new(),
            upvalue_names: Vec::new(),
        }
    }

    /// A synthetic script in the client's layout: main with two functions; the second sets the
    /// feedback data-layer key like the game's `OnSubmitFeedbackPressed`.
    pub(crate) fn sample_script() -> Vec<u8> {
        let feedback = proto(
            "GETGLOBAL 1 'LyShineDataLayerBus'\nGETTABLE 1 1 'Broadcast'\nGETTABLE 1 1 'SetData'\nLOADK 2 'UserFeedback.OpenedFromEscMenu'\nLOADBOOL 3 1 0\nCALL 1 3 1\nRETURN 0 1",
            1,
            0,
            Vec::new(),
        );
        let other = proto("RETURN 0 1", 1, 1, Vec::new());
        let main = proto("RETURN 0 1", 0, 0, vec![other, feedback]);
        let main = Proto {
            // CLOSURE is refused by the assembler; written by hand here.
            code: vec![encode_abx(OP_CLOSURE, 0, 0), encode_abc(OP_RETURN, 0, 1, 0)],
            ..main
        };
        write(&Script {
            prefix: vec![4, 0],
            main,
        })
    }

    #[test]
    fn a_script_reads_and_writes_back_the_same_bytes() {
        // `CLOSURE` in the main code is assembled by hand, so build it without `proto`.
        let bytes = sample_script();
        let script = parse(&bytes).expect("parsed");
        assert_eq!(script.prefix, [4, 0]);
        assert_eq!(script.main.protos.len(), 2);
        assert_eq!(write(&script), bytes);
    }

    #[test]
    fn code_assembles_and_disassembles_to_the_same_text() {
        let code = "GETGLOBAL 1 'ChatComponentBus'\nGETTABLE 1 1 'Broadcast'\nGETTABLE 1 1 'SendChatMessage'\nGETGLOBAL 2 'eChatMessageType_Area'\nLOADK 3 '!layer'\nLOADK 4 ''\nGETGLOBAL 5 'vector_ItemDescriptor'\nCALL 5 1 2\nCALL 1 5 1\nEQ 0 1 #2.5\nJMP 1\nLOADBOOL 0 1 0\nRETURN 0 1";
        let (instructions, constants) = assemble(&lines(code)).expect("assembled");
        assert_eq!(constants.len(), 8);
        let proto = Proto {
            code: instructions,
            constants,
            ..proto("RETURN 0 1", 1, 0, Vec::new())
        };
        assert_eq!(disassemble(&proto), lines(code));
        // The standard encoding: RETURN 0 1 0.
        assert_eq!(assemble(&lines("RETURN 0 1")).expect("ok").0, [0x0080_001E]);
    }

    #[test]
    fn bad_code_is_refused() {
        for code in [
            "FOO 1 2",
            "CLOSURE 0 0",
            "MOVE 'x' 1",
            "LOADK 0 1 2",
            "GETTABLE 300 1 2",
            "LOADK 0 'unclosed",
        ] {
            assert!(assemble(&lines(code)).is_err(), "{code}");
        }
    }

    #[test]
    fn one_function_is_replaced_when_its_hash_matches() {
        let bytes = sample_script();
        let script = parse(&bytes).expect("parsed");
        let hash = proto_sha256(function(&script, "main/1").expect("f"));
        let code = lines(
            "GETGLOBAL 1 'ChatComponentBus'\nGETTABLE 1 1 'Broadcast'\nGETTABLE 1 1 'SendChatMessage'\nGETGLOBAL 2 'eChatMessageType_Area'\nLOADK 3 '!layer'\nLOADK 4 ''\nGETGLOBAL 5 'vector_ItemDescriptor'\nCALL 5 1 2\nCALL 1 5 1\nRETURN 0 1",
        );
        let out = replace_function(&bytes, "main/1", &hash, 6, &code).expect("replaced");
        let back = parse(&out).expect("parsed");
        let new = function(&back, "main/1").expect("f");
        assert_eq!(disassemble(new), code);
        assert_eq!((new.params, new.upvalues, new.max_stack), (1, 0, 6));
        assert_eq!(
            back.main.protos[0], script.main.protos[0],
            "the other function stays"
        );
        assert_eq!(back.prefix, [4, 0]);
        assert!(matches!(
            replace_function(&out, "main/1", &hash, 6, &code),
            Err(LuaError::Changed { .. })
        ));
    }

    #[test]
    fn code_that_does_not_fit_is_refused() {
        let bytes = sample_script();
        let script = parse(&bytes).expect("parsed");
        let hash = |path: &str| proto_sha256(function(&script, path).expect("f"));
        let cases = [
            ("main/1", "LOADK 0 'x'", 4),
            ("main/1", "MOVE 9 0\nRETURN 0 1", 4),
            ("main/1", "JMP 5\nRETURN 0 1", 4),
            ("main/1", "GETUPVAL 0 0\nRETURN 0 1", 4),
            ("main/1", "RETURN 0 1", 0),
        ];
        for (path, code, stack) in cases {
            assert!(
                replace_function(&bytes, path, &hash(path), stack, &lines(code)).is_err(),
                "{code}"
            );
        }
        assert!(
            replace_function(
                &bytes,
                "main/0",
                &hash("main/0"),
                4,
                &lines("GETUPVAL 0 0\nRETURN 0 1")
            )
            .is_ok()
        );
        assert!(matches!(
            replace_function(&bytes, "main/7", &hash("main/0"), 4, &lines("RETURN 0 1")),
            Err(LuaError::NoFunction(_))
        ));
        assert_eq!(function_path("main/20/3"), Some(vec![20, 3]));
        assert_eq!(function_path("main"), Some(vec![]));
        assert_eq!(function_path("other/1"), None);
        assert_eq!(function_path("main//1"), None);
    }

    #[test]
    fn foreign_bytes_are_refused() {
        assert!(parse(b"hello").is_err());
        let mut bytes = sample_script();
        bytes[2 + 5] = 1;
        assert!(parse(&bytes).is_err(), "other format byte");
        let mut long = sample_script();
        long.push(0);
        assert!(parse(&long).is_err(), "trailing byte");
    }
}
