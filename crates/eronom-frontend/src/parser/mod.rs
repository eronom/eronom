mod declaration;
mod statement;
mod expression;
mod primary;
mod resolver;
mod type_parser;

use super::token::{Token, TokenType};
use super::ast::Stmt;

pub use resolver::{parse_and_resolve_imports, get_imported_file_paths, is_erm_client_module};

pub struct Parser {
    pub(crate) tokens: Vec<Token>,
    pub(crate) current: usize,
    pub file_path: String,
    pub(crate) scopes: Vec<std::collections::HashSet<String>>,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            current: 0,
            file_path: "".to_string(),
            scopes: vec![std::collections::HashSet::new()],
        }
    }

    pub fn with_file_path(mut self, path: String) -> Self {
        self.file_path = path;
        self
    }

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(std::collections::HashSet::new());
    }

    pub(crate) fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    pub(crate) fn declare_variable(&mut self, name: String) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name);
        }
    }

    pub(crate) fn peek(&self) -> &Token {
        &self.tokens[self.current]
    }

    pub(crate) fn previous(&self) -> &Token {
        &self.tokens[self.current - 1]
    }

    pub(crate) fn is_at_end(&self) -> bool {
        self.peek().ty == TokenType::Eof
    }

    pub(crate) fn advance(&mut self) -> &Token {
        if !self.is_at_end() {
            self.current += 1;
        }
        self.previous()
    }

    pub(crate) fn check(&self, ty: &TokenType) -> bool {
        if self.is_at_end() {
            return false;
        }
        &self.peek().ty == ty
    }

    pub(crate) fn is_async_function_or_arrow(&self) -> bool {
        if self.peek().ty != TokenType::Async {
            return false;
        }
        let next_ty = self.tokens.get(self.current + 1).map(|t| &t.ty);
        let next_next_ty = self.tokens.get(self.current + 2).map(|t| &t.ty);
        matches!(next_ty, Some(TokenType::Function) | Some(TokenType::LeftParen))
            || (matches!(next_ty, Some(TokenType::Identifier(_))) && matches!(next_next_ty, Some(TokenType::Arrow)))
    }

    pub(crate) fn is_raw_block(&self) -> bool {
        self.peek().ty == TokenType::Raw
            && self
                .tokens
                .get(self.current + 1)
                .map_or(false, |t| t.ty == TokenType::LeftBrace)
    }

    pub(crate) fn check_ident(&self) -> bool {
        if self.is_at_end() {
            return false;
        }
        matches!(self.peek().ty, TokenType::Identifier(_))
            || self.peek().ty == TokenType::Spawn
            || self.peek().ty == TokenType::On
            || self.peek().ty == TokenType::Concurrent
            || self.peek().ty == TokenType::Underscore
            || self.peek().ty == TokenType::From
            || self.peek().ty == TokenType::Default
            || self.peek().ty == TokenType::Typeof
            || (self.peek().ty == TokenType::Raw && !self.is_raw_block())
            || (self.peek().ty == TokenType::Async && !self.is_async_function_or_arrow())
    }

    pub(crate) fn match_token(&mut self, types: &[TokenType]) -> bool {
        for ty in types {
            if self.check(ty) {
                self.advance();
                return true;
            }
        }
        false
    }

    pub(crate) fn consume(&mut self, ty: TokenType, msg: &str) -> Result<&Token, String> {
        if self.check(&ty) {
            Ok(self.advance())
        } else {
            Err(format!("Error at line {}: {}", self.peek().line, msg))
        }
    }

    pub(crate) fn consume_ident(&mut self, msg: &str) -> Result<String, String> {
        if self.check_ident() {
            let tok = self.advance();
            match &tok.ty {
                TokenType::Identifier(name) => return Ok(name.clone()),
                TokenType::Spawn => return Ok("spawn".to_string()),
                TokenType::On => return Ok("on".to_string()),
                TokenType::Concurrent => return Ok("concurrent".to_string()),
                TokenType::Underscore => return Ok("_".to_string()),
                TokenType::From => return Ok("from".to_string()),
                TokenType::Default => return Ok("default".to_string()),
                TokenType::Typeof => return Ok("typeof".to_string()),
                TokenType::Raw => return Ok("raw".to_string()),
                TokenType::Async => return Ok("async".to_string()),
                _ => {}
            }
        }
        Err(format!("Error at line {}: {}", self.peek().line, msg))
    }

    pub(crate) fn consume_property_name(&mut self) -> Result<String, String> {
        let tok = self.peek().clone();
        let name = match &tok.ty {
            TokenType::Identifier(s) => s.clone(),
            TokenType::Number(n) => n.to_string(),
            TokenType::Type => "type".to_string(),
            TokenType::Await => "await".to_string(),
            TokenType::New => "new".to_string(),
            TokenType::Spawn => "spawn".to_string(),
            TokenType::On => "on".to_string(),
            TokenType::Concurrent => "concurrent".to_string(),
            TokenType::Underscore => "_".to_string(),
            TokenType::From => "from".to_string(),
            TokenType::Default => "default".to_string(),
            TokenType::Typeof => "typeof".to_string(),
            TokenType::Async => "async".to_string(),
            TokenType::Sync => "sync".to_string(),
            TokenType::Raw => "raw".to_string(),
            TokenType::Defer => "defer".to_string(),
            TokenType::ErrDefer => "errdefer".to_string(),
            TokenType::Mut => "mut".to_string(),
            TokenType::Sizeof => "sizeof".to_string(),
            TokenType::Alignof => "alignof".to_string(),
            TokenType::Offsetof => "offsetof".to_string(),
            TokenType::As => "as".to_string(),
            TokenType::Is => "is".to_string(),
            TokenType::In => "in".to_string(),
            TokenType::For => "for".to_string(),
            TokenType::If => "if".to_string(),
            TokenType::Else => "else".to_string(),
            TokenType::While => "while".to_string(),
            TokenType::Break => "break".to_string(),
            TokenType::Continue => "continue".to_string(),
            TokenType::Return => "return".to_string(),
            TokenType::Function => "function".to_string(),
            TokenType::Struct => "struct".to_string(),
            TokenType::Embed => "embed".to_string(),
            TokenType::Interface => "interface".to_string(),
            TokenType::Try => "try".to_string(),
            TokenType::Catch => "catch".to_string(),
            TokenType::Finally => "finally".to_string(),
            TokenType::Throw => "throw".to_string(),
            TokenType::Switch => "switch".to_string(),
            TokenType::Case => "case".to_string(),
            TokenType::Match => "match".to_string(),
            TokenType::Enum => "enum".to_string(),
            TokenType::Null => "null".to_string(),
            TokenType::True => "true".to_string(),
            TokenType::False => "false".to_string(),
            TokenType::Print => "print".to_string(),
            TokenType::Let => "let".to_string(),
            TokenType::Const => "const".to_string(),
            TokenType::Import => "import".to_string(),
            TokenType::Export => "export".to_string(),
            _ => {
                return Err(format!(
                    "Error at line {}: Expected property name or number after '.'.",
                    tok.line
                ));
            }
        };
        self.advance();
        Ok(name)
    }

    pub(crate) fn consume_prop_key(&mut self, msg: &str) -> Result<String, String> {
        if let TokenType::String(s) = &self.peek().ty {
            let s_clone = s.clone();
            self.advance();
            return Ok(s_clone);
        }
        self.consume_property_name().map_err(|_| format!("Error at line {}: {}", self.peek().line, msg))
    }

    pub fn parse(&mut self) -> Result<Vec<Stmt>, String> {
        let mut statements = Vec::new();
        while !self.is_at_end() {
            statements.push(self.declaration()?);
        }
        Ok(statements)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::ast::{Expr, PrimitiveType, TypeNode};
    use crate::frontend::lexer::lex;

    fn parse_src(src: &str) -> Vec<Stmt> {
        let tokens = lex(src);
        let mut parser = Parser::new(tokens);
        parser.parse().expect("Failed to parse source")
    }

    #[test]
    fn test_parse_manual_memory_packet_example() {
        let src = r#"
            struct Stats {
                packets_processed: int,
            }

            fn processNetworkPacket(buffer_size: int): Stats {
                let mut stats: Stats = Stats { packets_processed: 0 };

                raw {
                    let ptr: *i32 = Memory.alloc(buffer_size);
                    defer Memory.free(ptr);

                    ptr[0] = 0x12345678;
                    ptr[1] = 100;

                    let magic: i32 = ptr[0];
                    if (magic == 0x12345678) {
                        stats.packets_processed += 1;
                    }
                }

                return stats;
            }
        "#;
        let stmts = parse_src(src);
        assert_eq!(stmts.len(), 2);
        if let Stmt::VarDecl(fn_name, _, _, Expr::Function(_, ret, body, _, _), _) = &stmts[1] {
            assert_eq!(fn_name, "processNetworkPacket");
            assert_eq!(ret, &Some(TypeNode::Named("Stats".to_string(), vec![])));
            if let Stmt::Block(inner) = body.as_ref() {
                assert!(matches!(inner[1], Stmt::RawBlock(_, _)));
                if let Stmt::RawBlock(raw_body, _) = &inner[1] {
                    if let Stmt::Block(raw_stmts) = raw_body.as_ref() {
                        assert!(matches!(raw_stmts[1], Stmt::Defer(_, _)));
                    } else {
                        panic!("Expected block inside raw");
                    }
                }
            } else {
                panic!("Expected function body block");
            }
        } else {
            panic!("Expected function declaration");
        }
    }

    #[test]
    fn test_parse_pointer_slice_fixed_array_and_struct_fields() {
        let src = r#"
            struct RawBuffer {
                ptr: *u8,
                opt: ?*i32,
                view: []u8,
                fixed: [16]u8,
                len: usize,
                fn free(): void {
                    raw {
                        if (this.ptr != null) {
                            Memory.free(this.ptr);
                        }
                    }
                }
            }
        "#;
        let stmts = parse_src(src);
        if let Stmt::Struct(name, _, fields, methods, _) = &stmts[0] {
            assert_eq!(name, "RawBuffer");
            assert_eq!(fields[0], ("ptr".to_string(), "*u8".to_string()));
            assert_eq!(fields[1], ("opt".to_string(), "?*i32".to_string()));
            assert_eq!(fields[2], ("view".to_string(), "[]u8".to_string()));
            assert_eq!(fields[3], ("fixed".to_string(), "[16]u8".to_string()));
            assert_eq!(fields[4], ("len".to_string(), "usize".to_string()));
            assert_eq!(methods.len(), 1);
            assert_eq!(methods[0].0, "free");
        } else {
            panic!("Expected struct declaration");
        }
    }

    #[test]
    fn test_parse_generic_alloc_deref_addr_intrinsics_and_slices() {
        let src = r#"
            raw {
                let people: *Person = Memory.alloc<Person>(2);
                errdefer Memory.free(people);

                let first_ptr: *Person = &people[0];
                let val: Person = *first_ptr;
                *first_ptr = val;

                let s1: usize = sizeof(Person);
                let a1: usize = alignof(i32);
                let o1: usize = offsetof(Person, age);
                let sub = people[0..2];
                let head = people[..1];
                let tail = people[1..];
                let ok: bool = a1 < s1;
                let bits: u32 = 0b1010_0101;
                let oct: u32 = 0o755;
            }
        "#;
        let stmts = parse_src(src);
        assert_eq!(stmts.len(), 1);
        if let Stmt::RawBlock(body, _) = &stmts[0] {
            if let Stmt::Block(inner) = body.as_ref() {
                assert!(matches!(inner[0], Stmt::VarDecl(_, Some(TypeNode::Pointer(_)), false, Expr::GenericCall(_, _, _), _)));
                assert!(matches!(inner[1], Stmt::ErrDefer(_, _)));
                assert!(matches!(inner[2], Stmt::VarDecl(_, _, _, Expr::AddrOf(_, _), _)));
                assert!(matches!(inner[3], Stmt::VarDecl(_, _, _, Expr::Deref(_, _), _)));
                assert!(matches!(inner[4], Stmt::Expr(Expr::SetDeref(_, _, _))));
                assert!(matches!(inner[5], Stmt::VarDecl(_, Some(TypeNode::Primitive(PrimitiveType::Usize)), _, Expr::SizeOf(_, _), _)));
                assert!(matches!(inner[6], Stmt::VarDecl(_, _, _, Expr::AlignOf(_, _), _)));
                assert!(matches!(inner[7], Stmt::VarDecl(_, _, _, Expr::OffsetOf(_, _, _), _)));
                assert!(matches!(inner[8], Stmt::VarDecl(_, _, _, Expr::Slice(_, Some(_), Some(_)), _)));
                assert!(matches!(inner[9], Stmt::VarDecl(_, _, _, Expr::Slice(_, None, Some(_)), _)));
                assert!(matches!(inner[10], Stmt::VarDecl(_, _, _, Expr::Slice(_, Some(_), None), _)));
                assert!(matches!(inner[11], Stmt::VarDecl(_, _, _, Expr::Binary(_, _, _), _)));
            } else {
                panic!("Expected block inside raw");
            }
        } else {
            panic!("Expected raw block");
        }
    }

    #[test]
    fn test_contextual_raw_variable_backward_compat() {
        let src = r#"
            const raw = "\{\"ok\":true\}";
            let parsed = parse(raw);
            let mut count = 1;
            count += 2;
        "#;
        let stmts = parse_src(src);
        assert_eq!(stmts.len(), 4);

        // Verify multiline deref assignment without semicolons doesn't merge with previous expression
        let multiline = r#"
            raw {
                let a = *p
                *p = a
                let b = a
                * b
            }
        "#;
        let m_stmts = parse_src(multiline);
        if let Stmt::RawBlock(body, _) = &m_stmts[0] {
            if let Stmt::Block(inner) = body.as_ref() {
                assert!(matches!(inner[0], Stmt::VarDecl(_, _, _, Expr::Deref(_, _), _)));
                assert!(matches!(inner[1], Stmt::Expr(Expr::SetDeref(_, _, _))));
                assert!(matches!(inner[2], Stmt::VarDecl(_, _, _, Expr::Binary(_, _, _), _)));
            } else {
                panic!("Expected block");
            }
        } else {
            panic!("Expected raw block");
        }
    }
}
