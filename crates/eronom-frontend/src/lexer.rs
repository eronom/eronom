use std::iter::Peekable;
use std::str::Chars;
use super::token::{Token, TokenType};

pub struct Lexer<'a> {
    chars: Peekable<Chars<'a>>,
    line: usize,
    col: usize,
    saw_semicolon: bool,
    buffer: Vec<Token>,
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            chars: source.chars().peekable(),
            line: 1,
            col: 1,
            saw_semicolon: false,
            buffer: Vec::new(),
        }
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.chars.next();
        if c == Some('\n') {
            self.line += 1;
            self.col = 1;
        } else if c.is_some() {
            self.col += 1;
        }
        c
    }

    fn peek(&mut self) -> Option<&char> {
        self.chars.peek()
    }

    fn match_char(&mut self, expected: char) -> bool {
        if let Some(&c) = self.peek() {
            if c == expected {
                self.advance();
                return true;
            }
        }
        false
    }

    fn skip_whitespace(&mut self) {
        while let Some(&c) = self.peek() {
            if c == ';' {
                self.saw_semicolon = true;
                self.advance();
            } else if c.is_whitespace() {
                self.advance();
            } else if c == '/' {
                // Peek ahead to see if it's a comment
                let mut temp = self.chars.clone();
                temp.next();
                if temp.next() == Some('/') {
                    while let Some(&c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }

    pub fn next_token(&mut self) -> Token {
        if let Some(tok) = self.buffer.pop() {
            return tok;
        }

        self.skip_whitespace();
        let line = self.line;
        let col = self.col;
        let after_semicolon = std::mem::take(&mut self.saw_semicolon);

        let c = match self.advance() {
            Some(c) => c,
            None => {
                return Token {
                    ty: TokenType::Eof,
                    line,
                    col,
                    after_semicolon,
                };
            }
        };

        let ty = match c {
            '(' => TokenType::LeftParen,
            ')' => TokenType::RightParen,
            '{' => TokenType::LeftBrace,
            '}' => TokenType::RightBrace,
            '[' => TokenType::LeftBracket,
            ']' => TokenType::RightBracket,
            ',' => TokenType::Comma,
            ':' => {
                if self.match_char('=') {
                    TokenType::ColonEqual
                } else {
                    TokenType::Colon
                }
            }
            '@' => TokenType::At,
            '-' => {
                if self.match_char('-') {
                    TokenType::MinusMinus
                } else if self.match_char('=') {
                    TokenType::MinusEqual
                } else {
                    TokenType::Minus
                }
            }
            '+' => {
                if self.match_char('+') {
                    TokenType::PlusPlus
                } else if self.match_char('=') {
                    TokenType::PlusEqual
                } else {
                    TokenType::Plus
                }
            }
            '*' => {
                if self.match_char('=') {
                    TokenType::StarEqual
                } else {
                    TokenType::Star
                }
            }
            '/' => {
                if self.match_char('=') {
                    TokenType::SlashEqual
                } else {
                    TokenType::Slash
                }
            }
            '%' => {
                if self.match_char('=') {
                    TokenType::PercentEqual
                } else {
                    TokenType::Percent
                }
            }
            '&' => {
                if self.match_char('&') {
                    TokenType::And
                } else {
                    TokenType::Ampersand
                }
            }
            '|' => {
                if self.match_char('|') {
                    TokenType::Or
                } else {
                    TokenType::Pipe
                }
            }
            '^' => TokenType::Caret,
            '~' => TokenType::Tilde,
            '?' => TokenType::Question,
            '.' => {
                if self.match_char('.') {
                    TokenType::DotDot
                } else {
                    TokenType::Dot
                }
            }
            '!' => {
                if self.match_char('=') {
                    TokenType::BangEqual
                } else {
                    TokenType::Bang
                }
            }
            '=' => {
                if self.match_char('=') {
                    TokenType::EqualEqual
                } else if self.match_char('>') {
                    TokenType::Arrow
                } else {
                    TokenType::Equal
                }
            }
            '<' => {
                if self.match_char('<') {
                    TokenType::LessLess
                } else if self.match_char('=') {
                    TokenType::LessEqual
                } else {
                    TokenType::Less
                }
            }
            '>' => {
                if self.match_char('>') {
                    TokenType::GreaterGreater
                } else if self.match_char('=') {
                    TokenType::GreaterEqual
                } else {
                    TokenType::Greater
                }
            }
            '"' | '\'' => {
                let quote = c;
                let mut string = String::new();
                let mut tokens = Vec::new();

                while let Some(nc) = self.advance() {
                    if nc == '\\' {
                        if let Some(&next) = self.peek() {
                            if next == quote || next == '\\' || next == '{' || next == '}' || next == 'n' || next == 't' || next == 'r' || next == '"' || next == '\'' {
                                self.advance();
                                match next {
                                    'n' => string.push('\n'),
                                    't' => string.push('\t'),
                                    'r' => string.push('\r'),
                                    other => string.push(other),
                                }
                                continue;
                            }
                        }
                    }
                    if nc == quote {
                        break;
                    }
                    if nc == '{' {
                        tokens.push(Token {
                            ty: TokenType::String(string.clone()),
                            line: self.line,
                            col: self.col,
                            after_semicolon: false,
                        });
                        tokens.push(Token {
                            ty: TokenType::Plus,
                            line: self.line,
                            col: self.col,
                            after_semicolon: false,
                        });
                        string.clear();

                        let mut expr_str = String::new();
                        while let Some(ec) = self.advance() {
                            if ec == '}' {
                                break;
                            }
                            expr_str.push(ec);
                        }

                        let mut sub_lexer = Lexer::new(&expr_str);
                        loop {
                            let tok = sub_lexer.next_token();
                            if tok.ty == TokenType::Eof {
                                break;
                            }
                            tokens.push(tok);
                        }
                        tokens.push(Token {
                            ty: TokenType::Plus,
                            line: self.line,
                            col: self.col,
                            after_semicolon: false,
                        });
                    } else {
                        string.push(nc);
                    }
                }

                if tokens.is_empty() {
                    TokenType::String(string)
                } else {
                    if string.is_empty() {
                        tokens.pop();
                    } else {
                        tokens.push(Token {
                            ty: TokenType::String(string),
                            line: self.line,
                            col: self.col,
                            after_semicolon: false,
                        });
                    }
                    if let Some(first_tok) = tokens.first_mut() {
                        first_tok.after_semicolon = after_semicolon;
                    }
                    self.buffer.extend(tokens.into_iter().rev());
                    let first = self.buffer.pop().unwrap();
                    return first;
                }
            }
            _ if c.is_ascii_digit() => {
                if c == '0' {
                    if let Some(&radix_c) = self.peek() {
                        if matches!(radix_c, 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                            self.advance();
                            let radix = match radix_c {
                                'x' | 'X' => 16,
                                'b' | 'B' => 2,
                                _ => 8,
                            };
                            let mut digits = String::new();
                            while let Some(&nc) = self.peek() {
                                if nc == '_' {
                                    self.advance();
                                } else if nc.is_digit(radix) {
                                    digits.push(self.advance().unwrap());
                                } else {
                                    break;
                                }
                            }
                            let val = u64::from_str_radix(&digits, radix).unwrap_or(0);
                            return Token {
                                ty: TokenType::Number(val as f64),
                                line,
                                col,
                                after_semicolon,
                            };
                        }
                    }
                }

                let mut num = String::from(c);
                while let Some(&nc) = self.peek() {
                    if nc == '_' {
                        self.advance();
                    } else if nc.is_ascii_digit() {
                        num.push(self.advance().unwrap());
                    } else if nc == '.' {
                        // Check if it's the `..` operator
                        let mut temp = self.chars.clone();
                        temp.next(); // Consume the peeked '.'
                        if temp.peek() == Some(&'.') {
                            break;
                        }
                        num.push(self.advance().unwrap());
                    } else {
                        break;
                    }
                }
                TokenType::Number(num.parse().unwrap_or(0.0))
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let mut ident = String::from(c);
                while let Some(&nc) = self.peek() {
                    if nc.is_ascii_alphanumeric() || nc == '_' {
                        ident.push(self.advance().unwrap());
                    } else {
                        break;
                    }
                }
                match ident.as_str() {
                    "and" => TokenType::And,
                    "else" => TokenType::Else,
                    "false" => TokenType::False,
                    "for" => TokenType::For,
                    "if" => TokenType::If,
                    "null" => TokenType::Null,
                    "or" => TokenType::Or,
                    "print" => TokenType::Print,
                    "return" => TokenType::Return,
                    "true" => TokenType::True,
                    "let" => TokenType::Let,
                    "const" => TokenType::Const,
                    "in" => TokenType::In,
                    "import" => TokenType::Import,
                    "export" => TokenType::Export,
                    "from" => TokenType::From,
                    "fn" => TokenType::Function,
                    "function" => TokenType::Function,
                    "struct" => TokenType::Struct,
                    "embed" => TokenType::Embed,
                    "interface" => TokenType::Interface,
                    "concurrent" => TokenType::Concurrent,
                    "spawn" => TokenType::Spawn,
                    "on" => TokenType::On,
                    "while" => TokenType::While,
                    "break" => TokenType::Break,
                    "continue" => TokenType::Continue,
                    "try" => TokenType::Try,
                    "catch" => TokenType::Catch,
                    "finally" => TokenType::Finally,
                    "throw" => TokenType::Throw,
                    "switch" => TokenType::Switch,
                    "case" => TokenType::Case,
                    "default" => TokenType::Default,
                    "match" => TokenType::Match,
                    "typeof" => TokenType::Typeof,
                    "type" => TokenType::Type,
                    "as" => TokenType::As,
                    "is" => TokenType::Is,
                    "enum" => TokenType::Enum,
                    "async" => TokenType::Async,
                    "sync" => TokenType::Sync,
                    "raw" => TokenType::Raw,
                    "defer" => TokenType::Defer,
                    "errdefer" => TokenType::ErrDefer,
                    "mut" => TokenType::Mut,
                    "sizeof" => TokenType::Sizeof,
                    "alignof" => TokenType::Alignof,
                    "offsetof" => TokenType::Offsetof,
                    "await" => TokenType::Await,
                    "new" => TokenType::New,
                    "_" => TokenType::Underscore,
                    _ => TokenType::Identifier(ident),
                }
            }
            _ => TokenType::Eof, // Or an error token, but for simplicity...
        };

        Token {
            ty,
            line,
            col,
            after_semicolon,
        }
    }
}

pub fn lex(source: &str) -> Vec<Token> {
    let mut lexer = Lexer::new(source);
    let mut tokens = Vec::new();
    loop {
        let tok = lexer.next_token();
        let is_eof = tok.ty == TokenType::Eof;
        tokens.push(tok);
        if is_eof {
            break;
        }
    }
    tokens
}
