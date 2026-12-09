use std::fmt;
use super::token::TokenType;

pub fn escape_json_string(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceLocation {
    pub file_path: String,
    pub line: usize,
    pub col: usize,
}

impl SourceLocation {
    pub fn to_json(&self) -> String {
        let mut path_esc = String::new();
        escape_json_string(&mut path_esc, &self.file_path);
        format!(
            "{{\"file_path\":\"{}\",\"line\":{},\"col\":{}}}",
            path_esc, self.line, self.col
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimitiveType {
    Int,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    Float,
    F32,
    F64,
    Number,
    String,
    Str,
    Bool,
    Void,
    Any,
    Unknown,
    Never,
    Null,
}

impl PrimitiveType {
    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            PrimitiveType::Int
                | PrimitiveType::I8
                | PrimitiveType::U8
                | PrimitiveType::I16
                | PrimitiveType::U16
                | PrimitiveType::I32
                | PrimitiveType::U32
                | PrimitiveType::I64
                | PrimitiveType::U64
                | PrimitiveType::Isize
                | PrimitiveType::Usize
        )
    }

    pub fn is_float(&self) -> bool {
        matches!(
            self,
            PrimitiveType::Float | PrimitiveType::F32 | PrimitiveType::F64
        )
    }

    pub fn is_string_like(&self) -> bool {
        matches!(self, PrimitiveType::String | PrimitiveType::Str)
    }
}

impl fmt::Display for PrimitiveType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrimitiveType::Int => write!(f, "int"),
            PrimitiveType::I8 => write!(f, "i8"),
            PrimitiveType::U8 => write!(f, "u8"),
            PrimitiveType::I16 => write!(f, "i16"),
            PrimitiveType::U16 => write!(f, "u16"),
            PrimitiveType::I32 => write!(f, "i32"),
            PrimitiveType::U32 => write!(f, "u32"),
            PrimitiveType::I64 => write!(f, "i64"),
            PrimitiveType::U64 => write!(f, "u64"),
            PrimitiveType::Isize => write!(f, "isize"),
            PrimitiveType::Usize => write!(f, "usize"),
            PrimitiveType::Float => write!(f, "float"),
            PrimitiveType::F32 => write!(f, "f32"),
            PrimitiveType::F64 => write!(f, "f64"),
            PrimitiveType::Number => write!(f, "number"),
            PrimitiveType::String => write!(f, "string"),
            PrimitiveType::Str => write!(f, "str"),
            PrimitiveType::Bool => write!(f, "bool"),
            PrimitiveType::Void => write!(f, "void"),
            PrimitiveType::Any => write!(f, "any"),
            PrimitiveType::Unknown => write!(f, "unknown"),
            PrimitiveType::Never => write!(f, "never"),
            PrimitiveType::Null => write!(f, "null"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertySignature {
    pub name: String,
    pub ty: TypeNode,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeNode {
    Primitive(PrimitiveType),
    Array(Box<TypeNode>),
    Pointer(Box<TypeNode>),
    Slice(Box<TypeNode>),
    FixedArray(Box<TypeNode>, usize),
    Tuple(Vec<TypeNode>),
    Object(Vec<PropertySignature>),
    Function {
        params: Vec<TypeNode>,
        return_type: Box<TypeNode>,
    },
    Union(Vec<TypeNode>),
    Intersection(Vec<TypeNode>),
    Nullable(Box<TypeNode>),
    Named(String, Vec<TypeNode>),
    Literal(String),
}

impl TypeNode {
    pub fn from_ident(name: &str) -> Self {
        match name {
            "int" => TypeNode::Primitive(PrimitiveType::Int),
            "i8" => TypeNode::Primitive(PrimitiveType::I8),
            "u8" => TypeNode::Primitive(PrimitiveType::U8),
            "i16" => TypeNode::Primitive(PrimitiveType::I16),
            "u16" => TypeNode::Primitive(PrimitiveType::U16),
            "i32" => TypeNode::Primitive(PrimitiveType::I32),
            "u32" => TypeNode::Primitive(PrimitiveType::U32),
            "i64" => TypeNode::Primitive(PrimitiveType::I64),
            "u64" => TypeNode::Primitive(PrimitiveType::U64),
            "isize" => TypeNode::Primitive(PrimitiveType::Isize),
            "usize" => TypeNode::Primitive(PrimitiveType::Usize),
            "float" => TypeNode::Primitive(PrimitiveType::Float),
            "f32" => TypeNode::Primitive(PrimitiveType::F32),
            "f64" => TypeNode::Primitive(PrimitiveType::F64),
            "number" => TypeNode::Primitive(PrimitiveType::Number),
            "string" => TypeNode::Primitive(PrimitiveType::String),
            "str" => TypeNode::Primitive(PrimitiveType::Str),
            "bool" | "boolean" => TypeNode::Primitive(PrimitiveType::Bool),
            "void" => TypeNode::Primitive(PrimitiveType::Void),
            "any" => TypeNode::Primitive(PrimitiveType::Any),
            "unknown" => TypeNode::Primitive(PrimitiveType::Unknown),
            "never" => TypeNode::Primitive(PrimitiveType::Never),
            "null" => TypeNode::Primitive(PrimitiveType::Null),
            other => TypeNode::Named(other.to_string(), Vec::new()),
        }
    }

    /// Parses a serialized type string (e.g. `*i32`, `?*Person`, `[]u8`, `[16]u8`, `int[]`).
    pub fn from_type_str(raw: &str) -> Self {
        let s = raw.trim();
        if let Some(rest) = s.strip_prefix("?*") {
            return TypeNode::Nullable(Box::new(TypeNode::Pointer(Box::new(
                Self::from_type_str(rest),
            ))));
        }
        if let Some(rest) = s.strip_prefix('*') {
            return TypeNode::Pointer(Box::new(Self::from_type_str(rest)));
        }
        if let Some(rest) = s.strip_prefix("[]") {
            return TypeNode::Slice(Box::new(Self::from_type_str(rest)));
        }
        if let Some(after_open) = s.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                let len_str = after_open[..close_idx].trim();
                let rest = &after_open[close_idx + 1..];
                if let Ok(count) = len_str.parse::<usize>() {
                    if !rest.is_empty() {
                        return TypeNode::FixedArray(Box::new(Self::from_type_str(rest)), count);
                    }
                }
            }
        }
        if let Some(inner) = s.strip_suffix("[]") {
            return TypeNode::Array(Box::new(Self::from_type_str(inner)));
        }
        if let Some(inner) = s.strip_suffix('?') {
            return TypeNode::Nullable(Box::new(Self::from_type_str(inner)));
        }
        if let Some(lt) = s.find('<') {
            if s.ends_with('>') {
                let base = s[..lt].trim();
                let args_str = &s[lt + 1..s.len() - 1];
                let mut args = Vec::new();
                let mut depth = 0usize;
                let mut start = 0usize;
                for (i, ch) in args_str.char_indices() {
                    match ch {
                        '<' | '[' | '(' => depth += 1,
                        '>' | ']' | ')' => depth = depth.saturating_sub(1),
                        ',' if depth == 0 => {
                            let part = args_str[start..i].trim();
                            if !part.is_empty() {
                                args.push(Self::from_type_str(part));
                            }
                            start = i + 1;
                        }
                        _ => {}
                    }
                }
                let tail = args_str[start..].trim();
                if !tail.is_empty() {
                    args.push(Self::from_type_str(tail));
                }
                return TypeNode::Named(base.to_string(), args);
            }
        }
        Self::from_ident(s)
    }
}

impl fmt::Display for TypeNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypeNode::Primitive(p) => write!(f, "{}", p),
            TypeNode::Array(elem) => write!(f, "{}[]", elem),
            TypeNode::Pointer(elem) => write!(f, "*{}", elem),
            TypeNode::Slice(elem) => write!(f, "[]{}", elem),
            TypeNode::FixedArray(elem, len) => write!(f, "[{}]{}", len, elem),
            TypeNode::Tuple(elements) => {
                let inner = elements.iter().map(|e| e.to_string()).collect::<Vec<_>>().join(", ");
                write!(f, "[{}]", inner)
            }
            TypeNode::Object(props) => {
                let inner = props
                    .iter()
                    .map(|p| format!("{}{}: {}", p.name, if p.optional { "?" } else { "" }, p.ty))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(f, "{{ {} }}", inner)
            }
            TypeNode::Function { params, return_type } => {
                let inner = params.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(", ");
                write!(f, "({}) => {}", inner, return_type)
            }
            TypeNode::Union(members) => {
                let inner = members.iter().map(|m| m.to_string()).collect::<Vec<_>>().join(" | ");
                write!(f, "{}", inner)
            }
            TypeNode::Intersection(members) => {
                let inner = members.iter().map(|m| m.to_string()).collect::<Vec<_>>().join(" & ");
                write!(f, "{}", inner)
            }
            TypeNode::Nullable(inner) => {
                if matches!(inner.as_ref(), TypeNode::Pointer(_)) {
                    write!(f, "?{}", inner)
                } else {
                    write!(f, "{}?", inner)
                }
            }
            TypeNode::Named(name, args) => {
                if args.is_empty() {
                    write!(f, "{}", name)
                } else {
                    let inner = args.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", ");
                    write!(f, "{}<{}>", name, inner)
                }
            }
            TypeNode::Literal(lit) => write!(f, "{}", lit),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnParam {
    pub name: String,
    pub ty: Option<TypeNode>,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Literal(LiteralValue),
    Variable(String, SourceLocation),
    Assign(String, Box<Expr>, SourceLocation),
    Binary(Box<Expr>, TokenType, Box<Expr>),
    Logical(Box<Expr>, TokenType, Box<Expr>),
    Unary(TokenType, Box<Expr>),
    Prefix(TokenType, Box<Expr>),
    Postfix(TokenType, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    GenericCall(Box<Expr>, Vec<TypeNode>, Vec<Expr>),
    Get(Box<Expr>, String),
    Set(Box<Expr>, String, Box<Expr>),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Function(Vec<FnParam>, Option<TypeNode>, Box<Stmt>, bool, bool), // params, return_type, body, is_async, is_sync
    GetIndex(Box<Expr>, Box<Expr>),
    SetIndex(Box<Expr>, Box<Expr>, Box<Expr>),
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    Deref(Box<Expr>, SourceLocation),
    SetDeref(Box<Expr>, Box<Expr>, SourceLocation),
    AddrOf(Box<Expr>, SourceLocation),
    SizeOf(TypeNode, SourceLocation),
    AlignOf(TypeNode, SourceLocation),
    OffsetOf(String, String, SourceLocation),
    StructInst(String, Vec<(String, Expr)>, SourceLocation),
    Spawn(Box<Expr>),
    TypeCast(Box<Expr>, TypeNode, SourceLocation),
    Await(Box<Expr>),
    New(Box<Expr>),
}

#[derive(Debug, Clone)]
pub enum LiteralValue {
    Number(f64),
    String(String),
    Boolean(bool),
    Null,
}

#[derive(Debug, Clone)]
pub struct SwitchCase {
    pub values: Vec<Expr>,
    pub body: Box<Stmt>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Expr(Expr),
    Print(Expr),
    VarDecl(String, Option<TypeNode>, bool, Expr, SourceLocation), // name, type_annotation, is_const, initializer, location
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    For(String, Expr, Expr, Box<Stmt>), // var, start, end, body (range)
    ForIn(String, Expr, Box<Stmt>), // var, iterable, body (collection)
    Break,
    Continue,
    Throw(Expr),
    Try(Box<Stmt>, Option<(String, Box<Stmt>)>, Option<Box<Stmt>>), // try_body, catch_clause (param_name, catch_body), finally_body
    Switch(Expr, Vec<SwitchCase>, Option<Box<Stmt>>), // target_expr, cases, default_body
    Return(Option<Expr>, SourceLocation),
    Import(Vec<String>, String), // imported names, source path
    Export(Box<Stmt>), // exported declaration statement
    Struct(String, Vec<String>, Vec<(String, String)>, Vec<(String, Vec<String>, Stmt)>, SourceLocation), // name, composed, fields (name, type), methods (name, params, body), location
    Interface(String, Vec<(String, String)>, Vec<(String, Vec<String>)>, SourceLocation), // name, fields (name, type), methods (name, params), location
    Concurrent(Box<Stmt>),
    Sync(Box<Stmt>),
    RawBlock(Box<Stmt>, SourceLocation),
    Defer(Box<Stmt>, SourceLocation),
    ErrDefer(Box<Stmt>, SourceLocation),
    TypeAlias(String, Vec<String>, TypeNode, SourceLocation), // name, type_params, type_node, location
    Enum(String, Vec<(String, Option<LiteralValue>)>, SourceLocation), // name, variants (name, value), location
}

