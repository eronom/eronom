use super::Parser;
use crate::frontend::token::TokenType;
use crate::frontend::ast::{Expr, SourceLocation};

impl Parser {
    pub(crate) fn expression(&mut self) -> Result<Expr, String> {
        self.assignment()
    }

    pub(crate) fn assignment(&mut self) -> Result<Expr, String> {
        let expr = self.ternary()?;
        if self.match_token(&[
            TokenType::Equal,
            TokenType::PlusEqual,
            TokenType::MinusEqual,
            TokenType::StarEqual,
            TokenType::SlashEqual,
            TokenType::PercentEqual,
        ]) {
            let op_tok = self.previous().ty.clone();
            let value = self.assignment()?;

            let binary_op = match op_tok {
                TokenType::Equal => None,
                TokenType::PlusEqual => Some(TokenType::Plus),
                TokenType::MinusEqual => Some(TokenType::Minus),
                TokenType::StarEqual => Some(TokenType::Star),
                TokenType::SlashEqual => Some(TokenType::Slash),
                TokenType::PercentEqual => Some(TokenType::Percent),
                _ => None,
            };

            if let Some(bin_op) = binary_op {
                if let Expr::Variable(ref name, ref loc) = expr {
                    let bin_expr = Expr::Binary(
                        Box::new(Expr::Variable(name.clone(), loc.clone())),
                        bin_op,
                        Box::new(value),
                    );
                    return Ok(Expr::Assign(name.clone(), Box::new(bin_expr), loc.clone()));
                } else if let Expr::Get(ref obj, ref name) = expr {
                    let bin_expr = Expr::Binary(
                        Box::new(Expr::Get(obj.clone(), name.clone())),
                        bin_op,
                        Box::new(value),
                    );
                    return Ok(Expr::Set(obj.clone(), name.clone(), Box::new(bin_expr)));
                } else if let Expr::GetIndex(ref obj, ref index) = expr {
                    let bin_expr = Expr::Binary(
                        Box::new(Expr::GetIndex(obj.clone(), index.clone())),
                        bin_op,
                        Box::new(value),
                    );
                    return Ok(Expr::SetIndex(obj.clone(), index.clone(), Box::new(bin_expr)));
                } else if let Expr::Deref(ref ptr_expr, ref loc) = expr {
                    let bin_expr = Expr::Binary(
                        Box::new(Expr::Deref(ptr_expr.clone(), loc.clone())),
                        bin_op,
                        Box::new(value),
                    );
                    return Ok(Expr::SetDeref(ptr_expr.clone(), Box::new(bin_expr), loc.clone()));
                }
                return Err("Invalid assignment target.".to_string());
            } else {
                if let Expr::Variable(name, loc) = expr {
                    return Ok(Expr::Assign(name, Box::new(value), loc));
                } else if let Expr::Get(obj, name) = expr {
                    return Ok(Expr::Set(obj, name, Box::new(value)));
                } else if let Expr::GetIndex(obj, index) = expr {
                    return Ok(Expr::SetIndex(obj, index, Box::new(value)));
                } else if let Expr::Deref(ptr_expr, loc) = expr {
                    return Ok(Expr::SetDeref(ptr_expr, Box::new(value), loc));
                }
                return Err("Invalid assignment target.".to_string());
            }
        }
        Ok(expr)
    }

    pub(crate) fn ternary(&mut self) -> Result<Expr, String> {
        let mut expr = self.or()?;
        if self.match_token(&[TokenType::Question]) {
            let then_branch = self.expression()?;
            self.consume(TokenType::Colon, "Expected ':' after then expression in ternary operator.")?;
            let else_branch = self.ternary()?;
            expr = Expr::Ternary(Box::new(expr), Box::new(then_branch), Box::new(else_branch));
        }
        Ok(expr)
    }

    pub(crate) fn or(&mut self) -> Result<Expr, String> {
        let mut expr = self.and()?;
        while self.match_token(&[TokenType::Or]) {
            let operator = self.previous().ty.clone();
            let right = self.and()?;
            expr = Expr::Logical(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn and(&mut self) -> Result<Expr, String> {
        let mut expr = self.bitwise_or()?;
        while self.match_token(&[TokenType::And]) {
            let operator = self.previous().ty.clone();
            let right = self.bitwise_or()?;
            expr = Expr::Logical(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn bitwise_or(&mut self) -> Result<Expr, String> {
        let mut expr = self.bitwise_xor()?;
        while self.match_token(&[TokenType::Pipe]) {
            let operator = self.previous().ty.clone();
            let right = self.bitwise_xor()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn bitwise_xor(&mut self) -> Result<Expr, String> {
        let mut expr = self.bitwise_and()?;
        while self.match_token(&[TokenType::Caret]) {
            let operator = self.previous().ty.clone();
            let right = self.bitwise_and()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn bitwise_and(&mut self) -> Result<Expr, String> {
        let mut expr = self.equality()?;
        while !self.peek().after_semicolon && self.match_token(&[TokenType::Ampersand]) {
            let operator = self.previous().ty.clone();
            let right = self.equality()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn equality(&mut self) -> Result<Expr, String> {
        let mut expr = self.comparison()?;
        while self.match_token(&[TokenType::BangEqual, TokenType::EqualEqual]) {
            let operator = self.previous().ty.clone();
            let right = self.comparison()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn comparison(&mut self) -> Result<Expr, String> {
        let mut expr = self.type_cast()?;
        while self.match_token(&[
            TokenType::Greater,
            TokenType::GreaterEqual,
            TokenType::Less,
            TokenType::LessEqual,
        ]) {
            let operator = self.previous().ty.clone();
            let right = self.type_cast()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn type_cast(&mut self) -> Result<Expr, String> {
        let mut expr = self.shift()?;
        while self.match_token(&[TokenType::As]) {
            let loc = SourceLocation {
                file_path: self.file_path.clone(),
                line: self.previous().line,
                col: self.previous().col,
            };
            let ty = self.parse_type()?;
            expr = Expr::TypeCast(Box::new(expr), ty, loc);
        }
        Ok(expr)
    }

    pub(crate) fn shift(&mut self) -> Result<Expr, String> {
        let mut expr = self.term()?;
        while self.match_token(&[TokenType::LessLess, TokenType::GreaterGreater]) {
            let operator = self.previous().ty.clone();
            let right = self.term()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn term(&mut self) -> Result<Expr, String> {
        let mut expr = self.factor()?;
        while self.match_token(&[TokenType::Minus, TokenType::Plus]) {
            let operator = self.previous().ty.clone();
            let right = self.factor()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    fn looks_like_deref_assign_on_line(&self) -> bool {
        let mut idx = self.current;
        let line = match self.tokens.get(idx) {
            Some(tok) if tok.ty == TokenType::Star => tok.line,
            _ => return false,
        };
        while let Some(tok) = self.tokens.get(idx) {
            if tok.line != line || tok.after_semicolon {
                break;
            }
            if tok.ty == TokenType::Star {
                idx += 1;
            } else {
                break;
            }
        }
        if !self.tokens.get(idx).map_or(false, |t| {
            t.line == line && matches!(t.ty, TokenType::Identifier(_) | TokenType::LeftParen)
        }) {
            return false;
        }
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        while let Some(tok) = self.tokens.get(idx) {
            if tok.line != line || (idx > self.current && tok.after_semicolon) {
                return false;
            }
            match tok.ty {
                TokenType::LeftParen => paren_depth += 1,
                TokenType::RightParen => {
                    if paren_depth == 0 {
                        return false;
                    }
                    paren_depth -= 1;
                }
                TokenType::LeftBracket => bracket_depth += 1,
                TokenType::RightBracket => {
                    if bracket_depth == 0 {
                        return false;
                    }
                    bracket_depth -= 1;
                }
                TokenType::Equal
                | TokenType::PlusEqual
                | TokenType::MinusEqual
                | TokenType::StarEqual
                | TokenType::SlashEqual
                | TokenType::PercentEqual
                    if paren_depth == 0 && bracket_depth == 0 =>
                {
                    return true;
                }
                TokenType::Identifier(_) | TokenType::Dot | TokenType::Number(_) => {}
                _ if paren_depth == 0 && bracket_depth == 0 => return false,
                _ => {}
            }
            idx += 1;
        }
        false
    }

    pub(crate) fn factor(&mut self) -> Result<Expr, String> {
        let mut expr = self.unary()?;
        while !self.peek().after_semicolon
            && !(self.peek().ty == TokenType::Star
                && self.current > 0
                && self.peek().line > self.previous().line
                && self.looks_like_deref_assign_on_line())
            && self.match_token(&[TokenType::Slash, TokenType::Star, TokenType::Percent])
        {
            let operator = self.previous().ty.clone();
            let right = self.unary()?;
            expr = Expr::Binary(Box::new(expr), operator, Box::new(right));
        }
        Ok(expr)
    }

    pub(crate) fn unary(&mut self) -> Result<Expr, String> {
        if self.match_token(&[TokenType::Await]) {
            let expr = self.unary()?;
            return Ok(Expr::Await(Box::new(expr)));
        }
        if self.match_token(&[TokenType::Bang, TokenType::Minus, TokenType::Tilde, TokenType::Typeof]) {
            let operator = self.previous().ty.clone();
            let expr = self.unary()?;
            return Ok(Expr::Unary(operator, Box::new(expr)));
        }
        if self.match_token(&[TokenType::PlusPlus, TokenType::MinusMinus]) {
            let operator = self.previous().ty.clone();
            let expr = self.unary()?;
            return Ok(Expr::Prefix(operator, Box::new(expr)));
        }
        if self.match_token(&[TokenType::Star]) {
            let tok = self.previous().clone();
            let expr = self.unary()?;
            let loc = SourceLocation {
                file_path: self.file_path.clone(),
                line: tok.line,
                col: tok.col,
            };
            return Ok(Expr::Deref(Box::new(expr), loc));
        }
        if self.match_token(&[TokenType::Ampersand]) {
            let tok = self.previous().clone();
            let expr = self.unary()?;
            let loc = SourceLocation {
                file_path: self.file_path.clone(),
                line: tok.line,
                col: tok.col,
            };
            return Ok(Expr::AddrOf(Box::new(expr), loc));
        }
        if self.match_token(&[TokenType::Spawn, TokenType::On]) {
            let expr = self.call()?;
            return Ok(Expr::Spawn(Box::new(expr)));
        }
        self.call()
    }

    pub(crate) fn call(&mut self) -> Result<Expr, String> {
        let is_new = self.match_token(&[TokenType::New]);
        let mut expr = self.primary()?;
        let mut had_call = false;
        loop {
            if self.match_token(&[TokenType::LeftParen]) {
                let mut arguments = Vec::new();
                if !self.check(&TokenType::RightParen) {
                    loop {
                        arguments.push(self.expression()?);
                        if !self.match_token(&[TokenType::Comma]) {
                            break;
                        }
                    }
                }
                self.consume(TokenType::RightParen, "Expected ')' after arguments.")?;
                expr = Expr::Call(Box::new(expr), arguments);
                if is_new && !had_call {
                    expr = Expr::New(Box::new(expr));
                    had_call = true;
                }
            } else if self.check(&TokenType::Less)
                && matches!(expr, Expr::Variable(_, _) | Expr::Get(_, _))
            {
                let save_pos = self.current;
                self.advance(); // consume '<'
                let mut type_args = Vec::new();
                let mut parsed_types = !self.check(&TokenType::Greater);
                if parsed_types {
                    loop {
                        match self.parse_type() {
                            Ok(ty) => type_args.push(ty),
                            Err(_) => {
                                parsed_types = false;
                                break;
                            }
                        }
                        if !self.match_token(&[TokenType::Comma]) {
                            break;
                        }
                    }
                }
                if parsed_types
                    && self.match_token(&[TokenType::Greater])
                    && self.match_token(&[TokenType::LeftParen])
                {
                    let mut arguments = Vec::new();
                    if !self.check(&TokenType::RightParen) {
                        loop {
                            arguments.push(self.expression()?);
                            if !self.match_token(&[TokenType::Comma]) {
                                break;
                            }
                        }
                    }
                    self.consume(TokenType::RightParen, "Expected ')' after arguments.")?;
                    expr = Expr::GenericCall(Box::new(expr), type_args, arguments);
                    if is_new && !had_call {
                        expr = Expr::New(Box::new(expr));
                        had_call = true;
                    }
                } else {
                    self.current = save_pos;
                    break;
                }
            } else if self.match_token(&[TokenType::Dot]) {
                let name = self.consume_property_name()?;
                expr = Expr::Get(Box::new(expr), name);
            } else if self.match_token(&[TokenType::LeftBracket]) {
                if self.match_token(&[TokenType::DotDot]) {
                    let end = if self.check(&TokenType::RightBracket) {
                        None
                    } else {
                        Some(Box::new(self.expression()?))
                    };
                    self.consume(TokenType::RightBracket, "Expected ']' after slice.")?;
                    expr = Expr::Slice(Box::new(expr), None, end);
                } else {
                    let index = self.expression()?;
                    if self.match_token(&[TokenType::DotDot]) {
                        let end = if self.check(&TokenType::RightBracket) {
                            None
                        } else {
                            Some(Box::new(self.expression()?))
                        };
                        self.consume(TokenType::RightBracket, "Expected ']' after slice.")?;
                        expr = Expr::Slice(Box::new(expr), Some(Box::new(index)), end);
                    } else {
                        self.consume(TokenType::RightBracket, "Expected ']' after index.")?;
                        expr = Expr::GetIndex(Box::new(expr), Box::new(index));
                    }
                }
            } else if self.match_token(&[TokenType::PlusPlus, TokenType::MinusMinus]) {
                let operator = self.previous().ty.clone();
                expr = Expr::Postfix(operator, Box::new(expr));
            } else {
                break;
            }
        }
        if is_new && !had_call {
            expr = Expr::New(Box::new(expr));
        }
        Ok(expr)
    }
}
