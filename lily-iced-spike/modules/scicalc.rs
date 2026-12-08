// @dash-id: scicalc
// @dash-title: SciCalc
// @dash-icon: 󰪚
// @dash-lifecycle: stateful

//! Scientific calculator with pure-Rust AST engine (`RAD`/`DEG`/`GRAD`,
//! `NORM`/`SCI`/`ENG`, Lanczos `gamma`/`x!`, `ncr`/`npr`/`gcd`/`lcm`),
//! persistent variables & history (`scicalc.json` via `ModuleStorage`), and a
//! 400px `view_detail` multi-curve function grapher with pan, zoom, asymptote
//! detection, and hover coordinate trace.

use iced::advanced::graphics::color as gfx_color;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::text::{self as adv_text, Renderer as _, Text};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::{column, container, row, text, toggler, Id as WidgetId, Space};
use iced::{
    border, Alignment, Background, Border, Color, Element, Event, Length, Point, Rectangle, Size,
    Subscription, Task, Transformation, Vector,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::{E, PI, TAU};

use crate::core::events::{BusEvent, CoreEvent};
use crate::core::lily_config_dir;
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::style::widgets::{
    fav_item_btn, line_del_btn, plan_fmt_btn, primary_btn, score_badge, section_header, subnote,
    sys_card, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const SCICALC_INPUT_ID: &str = "scicalc-expr-input";
pub const MAX_HISTORY: usize = 60;

// =============================================================================
// SETTINGS & PERSISTENCE (~/.config/lily-dashboard/scicalc.json)
// =============================================================================

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AngleMode {
    #[default]
    Rad,
    Deg,
    Grad,
}

impl AngleMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rad => "RAD",
            Self::Deg => "DEG",
            Self::Grad => "GRAD",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Rad => Self::Deg,
            Self::Deg => Self::Grad,
            Self::Grad => Self::Rad,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NumFormat {
    #[default]
    Normal,
    Sci,
    Eng,
}

impl NumFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORM",
            Self::Sci => "SCI",
            Self::Eng => "ENG",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Normal => Self::Sci,
            Self::Sci => Self::Eng,
            Self::Eng => Self::Normal,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SciCalcSettings {
    pub angle_mode: AngleMode,
    pub num_format: NumFormat,
    pub precision: usize,
    pub implicit_mul: bool,
    pub show_grid: bool,
    pub show_labels: bool,
    pub show_trace: bool,
    pub curve_width: f64,
    pub graph_samples: usize,
    pub saved_curves: Vec<String>,
    pub variables: BTreeMap<String, f64>,
    pub history: Vec<(String, String)>,
}

impl Default for SciCalcSettings {
    fn default() -> Self {
        Self {
            angle_mode: AngleMode::Rad,
            num_format: NumFormat::Normal,
            precision: 6,
            implicit_mul: true,
            show_grid: true,
            show_labels: true,
            show_trace: true,
            curve_width: 2.2,
            graph_samples: 600,
            saved_curves: vec!["sin(x)".to_string()],
            variables: BTreeMap::new(),
            history: Vec::new(),
        }
    }
}

// =============================================================================
// PURE-RUST AST MATH PARSER & EVALUATOR
// =============================================================================

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    Bang,
    LParen,
    RParen,
    Comma,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    Fact(Box<Expr>),
    Bin {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
}

pub fn is_known_function(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "csc"
            | "sec"
            | "cot"
            | "asin"
            | "acos"
            | "atan"
            | "atan2"
            | "sinh"
            | "cosh"
            | "tanh"
            | "asinh"
            | "acosh"
            | "atanh"
            | "ln"
            | "log"
            | "log2"
            | "log10"
            | "exp"
            | "sqrt"
            | "cbrt"
            | "pow"
            | "abs"
            | "floor"
            | "ceil"
            | "round"
            | "sign"
            | "min"
            | "max"
            | "clamp"
            | "deg"
            | "rad"
            | "gamma"
            | "ncr"
            | "comb"
            | "npr"
            | "perm"
            | "gcd"
            | "lcm"
    )
}

pub fn tokenize(input: &str, implicit_mul: bool) -> Result<Vec<Token>, String> {
    let cleaned = input
        .replace('×', "*")
        .replace('÷', "/")
        .replace('−', "-")
        .replace('π', "pi")
        .replace('τ', "tau")
        .replace('φ', "phi")
        .replace('√', "sqrt");

    let chars: Vec<char> = cleaned.chars().collect();
    let mut raw = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            let mut has_dot = false;
            while i < chars.len() {
                if chars[i].is_ascii_digit() {
                    i += 1;
                } else if chars[i] == '.' && !has_dot {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                let mut j = i + 1;
                if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
                    j += 1;
                }
                if j < chars.len() && chars[j].is_ascii_digit() {
                    i = j;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let num_str: String = chars[start..i].iter().collect();
            let val = num_str
                .parse::<f64>()
                .map_err(|_| format!("Invalid number: {}", num_str))?;
            raw.push(Token::Num(val));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect::<String>().to_lowercase();
            raw.push(Token::Ident(ident));
            continue;
        }
        let tok = match c {
            '+' => Token::Plus,
            '-' => Token::Minus,
            '*' => Token::Star,
            '/' => Token::Slash,
            '%' => Token::Percent,
            '^' => Token::Caret,
            '!' => Token::Bang,
            '(' => Token::LParen,
            ')' => Token::RParen,
            ',' => Token::Comma,
            _ => return Err(format!("Unexpected character: '{}'", c)),
        };
        raw.push(tok);
        i += 1;
    }

    if !implicit_mul || raw.len() < 2 {
        return Ok(raw);
    }

    let mut out = Vec::with_capacity(raw.len() + 4);
    for cur in raw {
        if let Some(prev) = out.last() {
            let needs_mul = match (prev, &cur) {
                (Token::Num(_), Token::Ident(_) | Token::LParen) => true,
                (Token::RParen, Token::Num(_) | Token::Ident(_) | Token::LParen) => true,
                (Token::Bang, Token::Num(_) | Token::Ident(_) | Token::LParen) => true,
                (Token::Ident(name), Token::LParen) => !is_known_function(name),
                (Token::Ident(_), Token::Num(_)) => true,
                _ => false,
            };
            if needs_mul {
                out.push(Token::Star);
            }
        }
        out.push(cur);
    }
    Ok(out)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_add_sub()
    }

    fn parse_add_sub(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul_div()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul_div()?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul_div(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    // Standard math precedence: `-x^2` == `-(x^2)` and `2^-3` == `2^(-3)`
    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.next();
                let inner = self.parse_unary()?;
                Ok(Expr::Neg(Box::new(inner)))
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_postfix()?;
        if matches!(self.peek(), Some(Token::Caret)) {
            self.next();
            let rhs = self.parse_unary()?;
            Ok(Expr::Bin {
                op: BinOp::Pow,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        } else {
            Ok(lhs)
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        while matches!(self.peek(), Some(Token::Bang)) {
            self.next();
            expr = Expr::Fact(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Num(n)) => Ok(Expr::Num(n)),
            Some(Token::LParen) => {
                let inner = self.parse_expr()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err("Missing closing ')'".to_string());
                }
                Ok(inner)
            }
            Some(Token::Ident(name)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.next();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err(format!("Missing ')' after {}(...)", name));
                    }
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            Some(other) => Err(format!("Unexpected token: {:?}", other)),
            None => Err("Incomplete expression".to_string()),
        }
    }
}

pub fn parse_expression(input: &str, implicit_mul: bool) -> Result<Expr, String> {
    let tokens = tokenize(input, implicit_mul)?;
    if tokens.is_empty() {
        return Err("Empty expression".to_string());
    }
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err("Unexpected trailing tokens".to_string());
    }
    Ok(expr)
}

pub fn expr_uses_x(expr: &Expr) -> bool {
    match expr {
        Expr::Num(_) => false,
        Expr::Var(v) => v == "x",
        Expr::Neg(e) | Expr::Fact(e) => expr_uses_x(e),
        Expr::Bin { lhs, rhs, .. } => expr_uses_x(lhs) || expr_uses_x(rhs),
        Expr::Call { args, .. } => args.iter().any(expr_uses_x),
    }
}

/// Lanczos approximation for Gamma(z), enabling continuous `gamma(x)` and `x!`.
pub fn gamma_fn(z: f64) -> f64 {
    const COEFFS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if z < 0.5 {
        if (z - z.round()).abs() < 1e-12 {
            return f64::NAN;
        }
        PI / ((PI * z).sin() * gamma_fn(1.0 - z))
    } else {
        let z1 = z - 1.0;
        let mut x = COEFFS[0];
        for (i, &c) in COEFFS.iter().enumerate().skip(1) {
            x += c / (z1 + i as f64);
        }
        let t = z1 + 7.5;
        (2.0 * PI).sqrt() * t.powf(z1 + 0.5) * (-t).exp() * x
    }
}

pub fn factorial_fn(x: f64) -> f64 {
    if x < 0.0 && (x - x.round()).abs() < 1e-12 {
        return f64::NAN;
    }
    if x >= 0.0 && x <= 170.0 && (x - x.round()).abs() < 1e-12 {
        let n = x.round() as u64;
        let mut acc = 1.0_f64;
        for k in 2..=n {
            acc *= k as f64;
        }
        acc
    } else {
        gamma_fn(x + 1.0)
    }
}

pub fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

pub struct EvalCtx<'a> {
    pub angle_mode: AngleMode,
    pub ans: f64,
    pub x: Option<f64>,
    pub vars: &'a BTreeMap<String, f64>,
}

impl<'a> EvalCtx<'a> {
    fn to_rad(&self, a: f64) -> f64 {
        match self.angle_mode {
            AngleMode::Rad => a,
            AngleMode::Deg => a.to_radians(),
            AngleMode::Grad => a * PI / 200.0,
        }
    }

    fn from_rad(&self, r: f64) -> f64 {
        match self.angle_mode {
            AngleMode::Rad => r,
            AngleMode::Deg => r.to_degrees(),
            AngleMode::Grad => r * 200.0 / PI,
        }
    }

    pub fn eval(&self, expr: &Expr) -> Result<f64, String> {
        match expr {
            Expr::Num(n) => Ok(*n),
            Expr::Var(name) => match name.as_str() {
                "pi" => Ok(PI),
                "tau" => Ok(TAU),
                "e" => Ok(E),
                "phi" => Ok(1.618_033_988_749_895),
                "ans" => Ok(self.ans),
                "x" => self
                    .x
                    .ok_or_else(|| "Variable 'x' is for graphing — click Plot!".to_string()),
                other => self
                    .vars
                    .get(other)
                    .copied()
                    .ok_or_else(|| format!("Unknown variable '{}'", other)),
            },
            Expr::Neg(inner) => Ok(-self.eval(inner)?),
            Expr::Fact(inner) => Ok(factorial_fn(self.eval(inner)?)),
            Expr::Bin { op, lhs, rhs } => {
                let a = self.eval(lhs)?;
                let b = self.eval(rhs)?;
                Ok(match op {
                    BinOp::Add => a + b,
                    BinOp::Sub => a - b,
                    BinOp::Mul => a * b,
                    BinOp::Div => a / b,
                    BinOp::Mod => a % b,
                    BinOp::Pow => a.powf(b),
                })
            }
            Expr::Call { name, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a)?);
                }
                let need = |n: usize| -> Result<(), String> {
                    if vals.len() != n {
                        Err(format!("{}() takes {} argument(s)", name, n))
                    } else {
                        Ok(())
                    }
                };
                match name.as_str() {
                    "sin" => {
                        need(1)?;
                        Ok(self.to_rad(vals[0]).sin())
                    }
                    "cos" => {
                        need(1)?;
                        Ok(self.to_rad(vals[0]).cos())
                    }
                    "tan" => {
                        need(1)?;
                        Ok(self.to_rad(vals[0]).tan())
                    }
                    "csc" => {
                        need(1)?;
                        Ok(1.0 / self.to_rad(vals[0]).sin())
                    }
                    "sec" => {
                        need(1)?;
                        Ok(1.0 / self.to_rad(vals[0]).cos())
                    }
                    "cot" => {
                        need(1)?;
                        Ok(1.0 / self.to_rad(vals[0]).tan())
                    }
                    "asin" => {
                        need(1)?;
                        Ok(self.from_rad(vals[0].asin()))
                    }
                    "acos" => {
                        need(1)?;
                        Ok(self.from_rad(vals[0].acos()))
                    }
                    "atan" => {
                        need(1)?;
                        Ok(self.from_rad(vals[0].atan()))
                    }
                    "atan2" => {
                        need(2)?;
                        Ok(self.from_rad(vals[0].atan2(vals[1])))
                    }
                    "sinh" => {
                        need(1)?;
                        Ok(vals[0].sinh())
                    }
                    "cosh" => {
                        need(1)?;
                        Ok(vals[0].cosh())
                    }
                    "tanh" => {
                        need(1)?;
                        Ok(vals[0].tanh())
                    }
                    "asinh" => {
                        need(1)?;
                        Ok(vals[0].asinh())
                    }
                    "acosh" => {
                        need(1)?;
                        Ok(vals[0].acosh())
                    }
                    "atanh" => {
                        need(1)?;
                        Ok(vals[0].atanh())
                    }
                    "ln" => {
                        need(1)?;
                        Ok(vals[0].ln())
                    }
                    "log10" => {
                        need(1)?;
                        Ok(vals[0].log10())
                    }
                    "log2" => {
                        need(1)?;
                        Ok(vals[0].log2())
                    }
                    "log" => match vals.len() {
                        1 => Ok(vals[0].log10()),
                        2 => Ok(vals[1].log(vals[0])),
                        _ => Err("log() takes 1 arg log(x) or 2 args log(base, x)".to_string()),
                    },
                    "exp" => {
                        need(1)?;
                        Ok(vals[0].exp())
                    }
                    "sqrt" => {
                        need(1)?;
                        Ok(vals[0].sqrt())
                    }
                    "cbrt" => {
                        need(1)?;
                        Ok(vals[0].cbrt())
                    }
                    "pow" => {
                        need(2)?;
                        Ok(vals[0].powf(vals[1]))
                    }
                    "abs" => {
                        need(1)?;
                        Ok(vals[0].abs())
                    }
                    "floor" => {
                        need(1)?;
                        Ok(vals[0].floor())
                    }
                    "ceil" => {
                        need(1)?;
                        Ok(vals[0].ceil())
                    }
                    "round" => {
                        need(1)?;
                        Ok(vals[0].round())
                    }
                    "sign" => {
                        need(1)?;
                        Ok(if vals[0] > 0.0 {
                            1.0
                        } else if vals[0] < 0.0 {
                            -1.0
                        } else {
                            0.0
                        })
                    }
                    "min" => {
                        if vals.is_empty() {
                            return Err("min() needs at least 1 argument".to_string());
                        }
                        Ok(vals.into_iter().fold(f64::INFINITY, f64::min))
                    }
                    "max" => {
                        if vals.is_empty() {
                            return Err("max() needs at least 1 argument".to_string());
                        }
                        Ok(vals.into_iter().fold(f64::NEG_INFINITY, f64::max))
                    }
                    "clamp" => {
                        need(3)?;
                        Ok(vals[0].clamp(vals[1].min(vals[2]), vals[1].max(vals[2])))
                    }
                    "deg" => {
                        need(1)?;
                        Ok(vals[0].to_degrees())
                    }
                    "rad" => {
                        need(1)?;
                        Ok(vals[0].to_radians())
                    }
                    "gamma" => {
                        need(1)?;
                        Ok(gamma_fn(vals[0]))
                    }
                    "ncr" | "comb" => {
                        need(2)?;
                        let n = vals[0];
                        let r = vals[1];
                        Ok(factorial_fn(n) / (factorial_fn(r) * factorial_fn(n - r)))
                    }
                    "npr" | "perm" => {
                        need(2)?;
                        let n = vals[0];
                        let r = vals[1];
                        Ok(factorial_fn(n) / factorial_fn(n - r))
                    }
                    "gcd" => {
                        need(2)?;
                        Ok(
                            gcd_u64(vals[0].abs().round() as u64, vals[1].abs().round() as u64)
                                as f64,
                        )
                    }
                    "lcm" => {
                        need(2)?;
                        let a = vals[0].abs().round() as u64;
                        let b = vals[1].abs().round() as u64;
                        let g = gcd_u64(a, b);
                        Ok(if g == 0 {
                            0.0
                        } else {
                            ((a / g).saturating_mul(b)) as f64
                        })
                    }
                    _ => Err(format!("Unknown function '{}()'", name)),
                }
            }
        }
    }
}

pub fn trim_zeros(s: &str) -> String {
    if s.contains('.') {
        let t = s.trim_end_matches('0').trim_end_matches('.');
        if t == "-0" {
            "0".to_string()
        } else {
            t.to_string()
        }
    } else {
        s.to_string()
    }
}

pub fn format_number(val: f64, fmt: NumFormat, prec: usize) -> String {
    if val.is_nan() {
        return "NaN".to_string();
    }
    if val.is_infinite() {
        return if val.is_sign_positive() {
            "∞".to_string()
        } else {
            "-∞".to_string()
        };
    }
    let clean = if val.abs() < 1e-13 { 0.0 } else { val };

    match fmt {
        NumFormat::Sci => format!("{:.*e}", prec, clean),
        NumFormat::Eng => {
            if clean == 0.0 {
                return "0".to_string();
            }
            let exp3 = ((clean.abs().log10() / 3.0).floor() as i32) * 3;
            let mant = clean / 10_f64.powi(exp3);
            let s = trim_zeros(&format!("{:.*}", prec, mant));
            if exp3 == 0 {
                s
            } else {
                format!("{}e{:+}", s, exp3)
            }
        }
        NumFormat::Normal => {
            if clean == 0.0 {
                return "0".to_string();
            }
            let abs = clean.abs();
            if abs >= 1e12 || abs < 1e-6 {
                format!("{:.*e}", prec, clean)
            } else {
                trim_zeros(&format!("{:.*}", prec, clean))
            }
        }
    }
}

pub fn format_axis_tick(val: f64) -> String {
    if val.abs() < 1e-10 {
        return "0".to_string();
    }
    let abs = val.abs();
    if abs >= 1e5 || abs < 1e-3 {
        format!("{:.1e}", val)
    } else {
        trim_zeros(&format!("{:.3}", val))
    }
}

pub fn nice_grid_step(span: f64, target_lines: f64) -> f64 {
    let raw = (span.abs() / target_lines.max(2.0)).max(1e-12);
    let pow10 = 10_f64.powf(raw.log10().floor());
    let norm = raw / pow10;
    let nice = if norm < 1.5 {
        1.0
    } else if norm < 3.5 {
        2.0
    } else if norm < 7.5 {
        5.0
    } else {
        10.0
    };
    nice * pow10
}

// =============================================================================
// GRAPH VIEWPORT, ASYMPTOTE SEGMENTATION & CUSTOM VECTOR WIDGET
// =============================================================================

const CURVE_PALETTE: [Color; 4] = [
    Color::from_rgb(0.32, 0.88, 0.98), // Electric Cyan
    Color::from_rgb(0.96, 0.45, 0.78), // Neon Pink
    Color::from_rgb(0.98, 0.72, 0.25), // Warm Amber
    Color::from_rgb(0.45, 0.94, 0.62), // Mint Green
];

#[derive(Clone, Debug)]
pub struct PlottedCurve {
    pub raw: String,
    pub ast: Option<Expr>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphViewport {
    pub x_min: f64,
    pub x_max: f64,
    pub y_min: f64,
    pub y_max: f64,
}

impl Default for GraphViewport {
    fn default() -> Self {
        Self {
            x_min: -10.0,
            x_max: 10.0,
            y_min: -6.5,
            y_max: 6.5,
        }
    }
}

impl GraphViewport {
    pub fn world_to_screen(self, x: f64, y: f64, width: f64, height: f64) -> (f64, f64) {
        let wf = width.max(1.0);
        let hf = height.max(1.0);
        let x_span = (self.x_max - self.x_min).max(1e-9);
        let y_span = (self.y_max - self.y_min).max(1e-9);
        let px = (x - self.x_min) / x_span * wf;
        let py = hf - (y - self.y_min) / y_span * hf;
        (px, py)
    }

    pub fn screen_to_world(self, px: f64, py: f64, width: f64, height: f64) -> (f64, f64) {
        let wf = width.max(1.0);
        let hf = height.max(1.0);
        let x_span = (self.x_max - self.x_min).max(1e-9);
        let y_span = (self.y_max - self.y_min).max(1e-9);
        let x = self.x_min + (px / wf) * x_span;
        let y = self.y_min + ((hf - py) / hf) * y_span;
        (x, y)
    }

    pub fn pan_by_pixels(&mut self, dx_px: f64, dy_px: f64, width: f64, height: f64) {
        let wf = width.max(1.0);
        let hf = height.max(1.0);
        let x_span = self.x_max - self.x_min;
        let y_span = self.y_max - self.y_min;
        let dx_world = (dx_px / wf) * x_span;
        let dy_world = (dy_px / hf) * y_span;
        self.x_min -= dx_world;
        self.x_max -= dx_world;
        self.y_min += dy_world;
        self.y_max += dy_world;
    }

    pub fn zoom_at_pixel(&mut self, factor: f64, px: f64, py: f64, width: f64, height: f64) {
        let factor = factor.clamp(0.1, 10.0);
        let (wx, wy) = self.screen_to_world(px, py, width, height);
        let new_x_min = wx + (self.x_min - wx) * factor;
        let new_x_max = wx + (self.x_max - wx) * factor;
        let new_y_min = wy + (self.y_min - wy) * factor;
        let new_y_max = wy + (self.y_max - wy) * factor;
        if (new_x_max - new_x_min).abs() > 1e-9
            && (new_x_max - new_x_min).abs() < 1e9
            && (new_y_max - new_y_min).abs() > 1e-9
            && (new_y_max - new_y_min).abs() < 1e9
        {
            self.x_min = new_x_min;
            self.x_max = new_x_max;
            self.y_min = new_y_min;
            self.y_max = new_y_max;
        }
    }
}

pub fn sample_curve_polylines(
    ast: &Expr,
    viewport: GraphViewport,
    width: f64,
    height: f64,
    samples: usize,
    angle_mode: AngleMode,
    ans: f64,
    vars: &BTreeMap<String, f64>,
) -> Vec<Vec<(f32, f32)>> {
    let wf = width.max(1.0);
    let hf = height.max(1.0);
    let samples = samples.clamp(40, 2000);
    let x_span = (viewport.x_max - viewport.x_min).max(1e-9);
    let y_span = (viewport.y_max - viewport.y_min).max(1e-9);

    let mut polylines: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut prev_py = 0.0_f64;
    let mut prev_y = 0.0_f64;
    let mut has_prev = false;

    for s in 0..=samples {
        let x = viewport.x_min + (s as f64 / samples as f64) * x_span;
        let ctx = EvalCtx {
            angle_mode,
            ans,
            x: Some(x),
            vars,
        };
        match ctx.eval(ast) {
            Ok(y) if y.is_finite() => {
                let (px, py) = viewport.world_to_screen(x, y, wf, hf);
                let offscreen = py < -hf * 4.0 || py > hf * 5.0;
                if offscreen {
                    if current.len() >= 2 {
                        polylines.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                    has_prev = false;
                    continue;
                }

                let asymptote_jump = has_prev
                    && ((py - prev_py).abs() > hf * 0.85
                        || (prev_y * y < 0.0 && (y - prev_y).abs() > y_span * 0.85));

                if asymptote_jump {
                    if current.len() >= 2 {
                        polylines.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                }
                current.push((px as f32, py as f32));
                prev_py = py;
                prev_y = y;
                has_prev = true;
            }
            _ => {
                if current.len() >= 2 {
                    polylines.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                has_prev = false;
            }
        }
    }
    if current.len() >= 2 {
        polylines.push(current);
    }
    polylines
}

fn tessellate_polylines_to_mesh(
    polylines: &[Vec<(f32, f32)>],
    stroke_width: f32,
    color: Color,
    origin: Point,
    clip_bounds: Rectangle,
) -> Option<Mesh> {
    let half_w = (stroke_width * 0.5).max(0.5);
    let packed = gfx_color::pack(color);
    let mut vertices: Vec<SolidVertex2D> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    for poly in polylines {
        if poly.len() < 2 {
            continue;
        }
        for pair in poly.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-4 {
                continue;
            }
            let nx = -dy / len * half_w;
            let ny = dx / len * half_w;

            let base = vertices.len() as u32;
            let ox = origin.x;
            let oy = origin.y;
            vertices.push(SolidVertex2D {
                position: [ox + x0 + nx, oy + y0 + ny],
                color: packed,
            });
            vertices.push(SolidVertex2D {
                position: [ox + x0 - nx, oy + y0 - ny],
                color: packed,
            });
            vertices.push(SolidVertex2D {
                position: [ox + x1 + nx, oy + y1 + ny],
                color: packed,
            });
            vertices.push(SolidVertex2D {
                position: [ox + x1 - nx, oy + y1 - ny],
                color: packed,
            });

            indices.extend_from_slice(&[base, base + 1, base + 2, base + 2, base + 1, base + 3]);
        }
    }

    if indices.is_empty() {
        return None;
    }

    Some(Mesh::Solid {
        buffers: Indexed { vertices, indices },
        transformation: Transformation::IDENTITY,
        clip_bounds,
    })
}

#[derive(Default)]
struct GraphCanvasState {
    dragging: bool,
    last_cursor: Option<Point>,
}

struct GraphCanvas<'a> {
    viewport: GraphViewport,
    curves: &'a [PlottedCurve],
    angle_mode: AngleMode,
    ans: f64,
    vars: &'a BTreeMap<String, f64>,
    show_grid: bool,
    show_labels: bool,
    show_trace: bool,
    curve_width: f32,
    samples: usize,
    hover_local: Option<(f64, f64)>,
    bg_color: Color,
    border_color: Color,
    grid_color: Color,
    axis_color: Color,
    label_color: Color,
    trace_color: Color,
    badge_bg: Color,
    font_scale: f32,
}

impl<'a> Widget<SciCalcMsg, iced::Theme, iced::Renderer> for GraphCanvas<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<GraphCanvasState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(GraphCanvasState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.resolve(Length::Fill, Length::Fill, Size::new(360.0, 260.0));
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, SciCalcMsg>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let st = tree.state.downcast_mut::<GraphCanvasState>();

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    st.dragging = true;
                    st.last_cursor = Some(pos);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if st.dragging {
                    st.dragging = false;
                    st.last_cursor = None;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    if st.dragging {
                        if let Some(prev) = st.last_cursor {
                            let dx = (pos.x - prev.x) as f64;
                            let dy = (pos.y - prev.y) as f64;
                            st.last_cursor = Some(pos);
                            shell.publish(SciCalcMsg::GraphPan {
                                dx,
                                dy,
                                width: bounds.width as f64,
                                height: bounds.height as f64,
                            });
                            shell.capture_event();
                            return;
                        }
                    }
                    shell.publish(SciCalcMsg::GraphHover {
                        pos: Some((pos.x as f64, pos.y as f64)),
                        width: bounds.width as f64,
                        height: bounds.height as f64,
                    });
                } else if !st.dragging && self.hover_local.is_some() {
                    shell.publish(SciCalcMsg::GraphHover {
                        pos: None,
                        width: bounds.width as f64,
                        height: bounds.height as f64,
                    });
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                st.dragging = false;
                st.last_cursor = None;
                if self.hover_local.is_some() {
                    shell.publish(SciCalcMsg::GraphHover {
                        pos: None,
                        width: bounds.width as f64,
                        height: bounds.height as f64,
                    });
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    let dy = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => *y as f64,
                        mouse::ScrollDelta::Pixels { y, .. } => (*y as f64) / 24.0,
                    };
                    if dy.abs() > 1e-4 {
                        let factor = if dy > 0.0 { 0.85 } else { 1.18 };
                        shell.publish(SciCalcMsg::GraphZoom {
                            factor,
                            px: pos.x as f64,
                            py: pos.y as f64,
                            width: bounds.width as f64,
                            height: bounds.height as f64,
                        });
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<GraphCanvasState>();
        if st.dragging {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        let wf = bounds.width.max(1.0) as f64;
        let hf = bounds.height.max(1.0) as f64;
        let default_font = renderer.default_font();

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: border::Radius::from(8.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(self.bg_color),
        );

        let inner_clip = clipped.shrink(1.0);
        renderer.with_layer(inner_clip, |renderer| {
            let x_span = (self.viewport.x_max - self.viewport.x_min).max(1e-9);
            let y_span = (self.viewport.y_max - self.viewport.y_min).max(1e-9);
            let x_step = nice_grid_step(x_span, 7.0);
            let y_step = nice_grid_step(y_span, 6.0);

            if self.show_grid {
                let mut gx = (self.viewport.x_min / x_step).floor() * x_step;
                let mut guard = 0;
                while gx <= self.viewport.x_max && guard < 100 {
                    let (px, _) = self.viewport.world_to_screen(gx, 0.0, wf, hf);
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: bounds.x + px as f32,
                                y: bounds.y,
                                width: 1.0,
                                height: bounds.height,
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.grid_color),
                    );
                    gx += x_step;
                    guard += 1;
                }

                let mut gy = (self.viewport.y_min / y_step).floor() * y_step;
                guard = 0;
                while gy <= self.viewport.y_max && guard < 100 {
                    let (_, py) = self.viewport.world_to_screen(0.0, gy, wf, hf);
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: bounds.x,
                                y: bounds.y + py as f32,
                                width: bounds.width,
                                height: 1.0,
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.grid_color),
                    );
                    gy += y_step;
                    guard += 1;
                }
            }

            let (origin_x, origin_y) = self.viewport.world_to_screen(0.0, 0.0, wf, hf);
            if origin_y >= 0.0 && origin_y <= hf {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: bounds.x,
                            y: bounds.y + origin_y as f32,
                            width: bounds.width,
                            height: 1.4,
                        },
                        ..renderer::Quad::default()
                    },
                    Background::Color(self.axis_color),
                );
            }
            if origin_x >= 0.0 && origin_x <= wf {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: bounds.x + origin_x as f32,
                            y: bounds.y,
                            width: 1.4,
                            height: bounds.height,
                        },
                        ..renderer::Quad::default()
                    },
                    Background::Color(self.axis_color),
                );
            }

            if self.show_labels {
                let label_y = origin_y.clamp(14.0, hf - 14.0);
                let mut gx = (self.viewport.x_min / x_step).floor() * x_step;
                let mut guard = 0;
                while gx <= self.viewport.x_max && guard < 80 {
                    if gx.abs() > x_step * 0.25 {
                        let (px, _) = self.viewport.world_to_screen(gx, 0.0, wf, hf);
                        if px > 14.0 && px < wf - 28.0 {
                            renderer.fill_text(
                                Text {
                                    content: format_axis_tick(gx),
                                    bounds: Size::new(48.0, 14.0),
                                    size: iced::Pixels((9.5 * self.font_scale).round().max(8.0)),
                                    line_height: adv_text::LineHeight::default(),
                                    font: default_font,
                                    align_x: adv_text::Alignment::Left,
                                    align_y: iced::alignment::Vertical::Top,
                                    shaping: adv_text::Shaping::Basic,
                                    wrapping: adv_text::Wrapping::None,
                                },
                                Point::new(bounds.x + px as f32 + 2.0, bounds.y + label_y as f32 - 12.0),
                                self.label_color,
                                inner_clip,
                            );
                        }
                    }
                    gx += x_step;
                    guard += 1;
                }

                let label_x = origin_x.clamp(4.0, wf - 42.0);
                let mut gy = (self.viewport.y_min / y_step).floor() * y_step;
                guard = 0;
                while gy <= self.viewport.y_max && guard < 80 {
                    if gy.abs() > y_step * 0.25 {
                        let (_, py) = self.viewport.world_to_screen(0.0, gy, wf, hf);
                        if py > 12.0 && py < hf - 12.0 {
                            renderer.fill_text(
                                Text {
                                    content: format_axis_tick(gy),
                                    bounds: Size::new(48.0, 14.0),
                                    size: iced::Pixels((9.5 * self.font_scale).round().max(8.0)),
                                    line_height: adv_text::LineHeight::default(),
                                    font: default_font,
                                    align_x: adv_text::Alignment::Left,
                                    align_y: iced::alignment::Vertical::Top,
                                    shaping: adv_text::Shaping::Basic,
                                    wrapping: adv_text::Wrapping::None,
                                },
                                Point::new(bounds.x + label_x as f32 + 4.0, bounds.y + py as f32 - 11.0),
                                self.label_color,
                                inner_clip,
                            );
                        }
                    }
                    gy += y_step;
                    guard += 1;
                }
            }

            // Plot curves via Mesh::Solid
            for (idx, curve) in self.curves.iter().enumerate() {
                let Some(ref ast) = curve.ast else {
                    continue;
                };
                let col = CURVE_PALETTE[idx % CURVE_PALETTE.len()];
                let polylines = sample_curve_polylines(
                    ast,
                    self.viewport,
                    wf,
                    hf,
                    self.samples,
                    self.angle_mode,
                    self.ans,
                    self.vars,
                );
                if let Some(mesh) = tessellate_polylines_to_mesh(
                    &polylines,
                    self.curve_width,
                    col,
                    bounds.position(),
                    inner_clip,
                ) {
                    renderer.draw_mesh(mesh);
                }
            }

            // Hover crosshair + sample points + coordinate badge
            if self.show_trace {
                if let Some((hx, hy)) = self.hover_local {
                    let cx = bounds.x + hx as f32;
                    let cy = bounds.y + hy as f32;
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: cx,
                                y: bounds.y,
                                width: 1.0,
                                height: bounds.height,
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.trace_color),
                    );
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: bounds.x,
                                y: cy,
                                width: bounds.width,
                                height: 1.0,
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.trace_color),
                    );

                    let (wx, wy) = self.viewport.screen_to_world(hx, hy, wf, hf);
                    let mut trace_summary =
                        format!("x={}", format_axis_tick(wx));
                    let mut first_y = None;

                    for (idx, curve) in self.curves.iter().enumerate() {
                        let Some(ref ast) = curve.ast else {
                            continue;
                        };
                        let ctx = EvalCtx {
                            angle_mode: self.angle_mode,
                            ans: self.ans,
                            x: Some(wx),
                            vars: self.vars,
                        };
                        if let Ok(yv) = ctx.eval(ast) {
                            if yv.is_finite() {
                                if first_y.is_none() {
                                    first_y = Some(yv);
                                    trace_summary = format!(
                                        "x={}  y={}",
                                        format_axis_tick(wx),
                                        format_axis_tick(yv)
                                    );
                                }
                                let (_, py) = self.viewport.world_to_screen(wx, yv, wf, hf);
                                if py >= 0.0 && py <= hf {
                                    let col = CURVE_PALETTE[idx % CURVE_PALETTE.len()];
                                    renderer.fill_quad(
                                        renderer::Quad {
                                            bounds: Rectangle {
                                                x: cx - 3.5,
                                                y: bounds.y + py as f32 - 3.5,
                                                width: 7.0,
                                                height: 7.0,
                                            },
                                            border: Border {
                                                color: Color::WHITE,
                                                width: 1.0,
                                                radius: border::Radius::from(99.0),
                                            },
                                            ..renderer::Quad::default()
                                        },
                                        Background::Color(col),
                                    );
                                }
                            }
                        }
                    }

                    if first_y.is_none() {
                        trace_summary = format!(
                            "x={}  y={}",
                            format_axis_tick(wx),
                            format_axis_tick(wy)
                        );
                    }

                    let badge_fs = (10.0 * self.font_scale).round().max(8.0);
                    let badge_w = (148.0 * self.font_scale.max(1.0)).round();
                    let badge_h = (18.0 * self.font_scale.max(1.0)).round();
                    let bx = (cx + 8.0).min(bounds.x + bounds.width - badge_w - 6.0).max(bounds.x + 4.0);
                    let by = (cy - badge_h - 6.0).max(bounds.y + 4.0);
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: bx,
                                y: by,
                                width: badge_w,
                                height: badge_h,
                            },
                            border: Border {
                                color: self.border_color,
                                width: 1.0,
                                radius: border::Radius::from(4.0),
                            },
                            ..renderer::Quad::default()
                        },
                        Background::Color(self.badge_bg),
                    );
                    renderer.fill_text(
                        Text {
                            content: trace_summary,
                            bounds: Size::new(badge_w - 8.0, badge_h),
                            size: iced::Pixels(badge_fs),
                            line_height: adv_text::LineHeight::default(),
                            font: default_font,
                            align_x: adv_text::Alignment::Left,
                            align_y: iced::alignment::Vertical::Center,
                            shaping: adv_text::Shaping::Basic,
                            wrapping: adv_text::Wrapping::None,
                        },
                        Point::new(bx + 5.0, by + badge_h * 0.5),
                        self.label_color,
                        inner_clip,
                    );
                }
            }
        });
    }
}

// =============================================================================
// SCICALC TAB MODULE
// =============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SciSubView {
    #[default]
    Calc,
    Vars,
    Hist,
    Opts,
}

#[derive(Clone, Debug)]
pub enum SciCalcMsg {
    SwitchSubView(SciSubView),
    ToggleGraphPane,
    CycleAngleMode,
    CycleNumFormat,
    ExprInputChanged(String),
    AppendToken(String),
    BackspaceExpr,
    ClearExpr,
    EvaluateExpr,
    PlotCurrentExpr,
    CopyResult,
    CurveInputChanged(String),
    AddCurve,
    RemoveCurve(usize),
    GraphAutoFitY,
    GraphZoomCenter(f64),
    GraphReset,
    GraphPan {
        dx: f64,
        dy: f64,
        width: f64,
        height: f64,
    },
    GraphZoom {
        factor: f64,
        px: f64,
        py: f64,
        width: f64,
        height: f64,
    },
    GraphHover {
        pos: Option<(f64, f64)>,
        width: f64,
        height: f64,
    },
    VarNameChanged(String),
    VarValueChanged(String),
    SaveVar,
    InsertVar(String),
    DeleteVar(String),
    RecallHistory(String),
    ClearHistory,
    AdjustPrecision(i32),
    ToggleImplicitMul,
    ToggleShowGrid,
    ToggleShowLabels,
    ToggleShowTrace,
    ClearAllCurves,
    ToggleDetailSettings(bool),
    Persisted,
}

pub struct SciCalcTab {
    storage: ModuleStorage,
    settings: SciCalcSettings,
    sub_view: SciSubView,
    graph_open: bool,
    detail_settings_open: bool,
    expr_input: String,
    curve_input: String,
    var_name_input: String,
    var_val_input: String,
    ans: f64,
    last_expr: String,
    last_result_str: String,
    error_note: Option<String>,
    curves: Vec<PlottedCurve>,
    viewport: GraphViewport,
    hover_local: Option<(f64, f64)>,
    hover_size: (f64, f64),
}

impl SciCalcTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::at_path(lily_config_dir().join("scicalc.json"), false);
        Self::with_storage(storage)
    }

    pub fn with_storage(storage: ModuleStorage) -> Self {
        let settings: SciCalcSettings = storage.load().unwrap_or_default();
        let mut tab = Self {
            storage,
            settings,
            sub_view: SciSubView::Calc,
            graph_open: false,
            detail_settings_open: false,
            expr_input: String::new(),
            curve_input: String::new(),
            var_name_input: String::new(),
            var_val_input: String::new(),
            ans: 0.0,
            last_expr: String::new(),
            last_result_str: "0".to_string(),
            error_note: None,
            curves: Vec::new(),
            viewport: GraphViewport::default(),
            hover_local: None,
            hover_size: (360.0, 260.0),
        };
        tab.rebuild_curve_asts();
        tab
    }

    pub fn rebuild_curve_asts(&mut self) {
        let imp = self.settings.implicit_mul;
        self.curves = self
            .settings
            .saved_curves
            .iter()
            .take(4)
            .map(|raw| {
                let cleaned = strip_curve_prefix(raw);
                match parse_expression(cleaned, imp) {
                    Ok(ast) => PlottedCurve {
                        raw: cleaned.to_string(),
                        ast: Some(ast),
                        error: None,
                    },
                    Err(e) => PlottedCurve {
                        raw: cleaned.to_string(),
                        ast: None,
                        error: Some(e),
                    },
                }
            })
            .collect();
    }

    pub fn eval_text(&self, raw: &str) -> Result<(Option<String>, f64, bool), String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(String::new());
        }

        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let var_name = lhs.trim().to_lowercase();
            let valid_var = !var_name.is_empty()
                && var_name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && var_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            let reserved = matches!(
                var_name.as_str(),
                "pi" | "tau" | "e" | "phi" | "ans" | "x" | "y"
            ) || is_known_function(&var_name);

            if valid_var && !reserved {
                let ast = parse_expression(rhs.trim(), self.settings.implicit_mul)?;
                let ctx = EvalCtx {
                    angle_mode: self.settings.angle_mode,
                    ans: self.ans,
                    x: None,
                    vars: &self.settings.variables,
                };
                let val = ctx.eval(&ast)?;
                return Ok((Some(var_name), val, false));
            }
        }

        let ast = parse_expression(trimmed, self.settings.implicit_mul)?;
        if expr_uses_x(&ast) {
            return Ok((None, f64::NAN, true));
        }
        let ctx = EvalCtx {
            angle_mode: self.settings.angle_mode,
            ans: self.ans,
            x: None,
            vars: &self.settings.variables,
        };
        let val = ctx.eval(&ast)?;
        Ok((None, val, false))
    }

    pub fn add_curve_expr(&mut self, expr_str: &str) -> bool {
        let cleaned = strip_curve_prefix(expr_str).to_string();
        if cleaned.is_empty() {
            return false;
        }
        if !self.settings.saved_curves.iter().any(|c| c == &cleaned) {
            if self.settings.saved_curves.len() >= 4 {
                self.settings.saved_curves.remove(0);
            }
            self.settings.saved_curves.push(cleaned);
            self.rebuild_curve_asts();
            true
        } else {
            false
        }
    }

    pub fn auto_fit_y(&mut self) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let steps = 240;
        let span = self.viewport.x_max - self.viewport.x_min;
        for c in &self.curves {
            let Some(ref ast) = c.ast else {
                continue;
            };
            for i in 0..=steps {
                let x = self.viewport.x_min + (i as f64 / steps as f64) * span;
                let ec = EvalCtx {
                    angle_mode: self.settings.angle_mode,
                    ans: self.ans,
                    x: Some(x),
                    vars: &self.settings.variables,
                };
                if let Ok(y) = ec.eval(ast) {
                    if y.is_finite() && y.abs() < 1e6 {
                        lo = lo.min(y);
                        hi = hi.max(y);
                    }
                }
            }
        }
        if lo.is_finite() && hi.is_finite() {
            let pad = ((hi - lo) * 0.15).max(1.0);
            self.viewport.y_min = lo - pad;
            self.viewport.y_max = hi + pad;
        }
    }

    fn persist_task(&self) -> Task<SciCalcMsg> {
        self.storage
            .save_debounced(&self.settings, SciCalcMsg::Persisted)
    }

    fn evaluate_current(&mut self) -> Task<SciCalcMsg> {
        let raw = self.expr_input.trim().to_string();
        if raw.is_empty() {
            return Task::none();
        }
        match self.eval_text(&raw) {
            Ok((var_assign, val, is_graph_expr)) => {
                self.error_note = None;
                if is_graph_expr {
                    self.add_curve_expr(&raw);
                    self.graph_open = true;
                    self.last_expr = format!("y = {}", strip_curve_prefix(&raw));
                    self.last_result_str = "Plotted".to_string();
                    return self.persist_task();
                }
                if let Some(name) = var_assign {
                    self.settings.variables.insert(name.clone(), val);
                }
                if val.is_finite() {
                    self.ans = val;
                }
                let formatted = format_number(val, self.settings.num_format, self.settings.precision);
                self.last_expr = raw.clone();
                self.last_result_str = formatted.clone();
                self.settings.history.insert(0, (raw, formatted));
                self.settings.history.truncate(MAX_HISTORY);
                self.persist_task()
            }
            Err(e) => {
                if !e.is_empty() {
                    self.error_note = Some(e);
                }
                Task::none()
            }
        }
    }

    fn hover_readout_text(&self) -> String {
        let Some((hx, _)) = self.hover_local else {
            return format!(
                "x: [{}, {}]  y: [{}, {}]",
                format_axis_tick(self.viewport.x_min),
                format_axis_tick(self.viewport.x_max),
                format_axis_tick(self.viewport.y_min),
                format_axis_tick(self.viewport.y_max),
            );
        };
        let (wx, _) = self
            .viewport
            .screen_to_world(hx, 0.0, self.hover_size.0, self.hover_size.1);
        let mut parts = vec![format!("x = {}", format_axis_tick(wx))];
        for (i, c) in self.curves.iter().enumerate() {
            if let Some(ref ast) = c.ast {
                let ctx = EvalCtx {
                    angle_mode: self.settings.angle_mode,
                    ans: self.ans,
                    x: Some(wx),
                    vars: &self.settings.variables,
                };
                if let Ok(yv) = ctx.eval(ast) {
                    if yv.is_finite() {
                        parts.push(format!("f{} = {}", i + 1, format_axis_tick(yv)));
                    }
                }
            }
        }
        parts.join("  |  ")
    }

    fn view_keypad<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SciCalcMsg> {
        let key_rows: [&[(&str, SciCalcMsg)]; 7] = [
            &[
                ("sin", SciCalcMsg::AppendToken("sin(".into())),
                ("cos", SciCalcMsg::AppendToken("cos(".into())),
                ("tan", SciCalcMsg::AppendToken("tan(".into())),
                ("ln", SciCalcMsg::AppendToken("ln(".into())),
                ("log", SciCalcMsg::AppendToken("log(".into())),
            ],
            &[
                ("x^y", SciCalcMsg::AppendToken("^".into())),
                ("sqrt", SciCalcMsg::AppendToken("sqrt(".into())),
                ("gamma", SciCalcMsg::AppendToken("gamma(".into())),
                ("x!", SciCalcMsg::AppendToken("!".into())),
                ("ncr", SciCalcMsg::AppendToken("ncr(".into())),
            ],
            &[
                ("npr", SciCalcMsg::AppendToken("npr(".into())),
                ("gcd", SciCalcMsg::AppendToken("gcd(".into())),
                ("lcm", SciCalcMsg::AppendToken("lcm(".into())),
                ("(", SciCalcMsg::AppendToken("(".into())),
                (")", SciCalcMsg::AppendToken(")".into())),
            ],
            &[
                ("pi", SciCalcMsg::AppendToken("pi".into())),
                ("e", SciCalcMsg::AppendToken("e".into())),
                ("ans", SciCalcMsg::AppendToken("ans".into())),
                ("x", SciCalcMsg::AppendToken("x".into())),
                ("C", SciCalcMsg::ClearExpr),
            ],
            &[
                ("7", SciCalcMsg::AppendToken("7".into())),
                ("8", SciCalcMsg::AppendToken("8".into())),
                ("9", SciCalcMsg::AppendToken("9".into())),
                ("/", SciCalcMsg::AppendToken("/".into())),
                ("<-", SciCalcMsg::BackspaceExpr),
            ],
            &[
                ("4", SciCalcMsg::AppendToken("4".into())),
                ("5", SciCalcMsg::AppendToken("5".into())),
                ("6", SciCalcMsg::AppendToken("6".into())),
                ("*", SciCalcMsg::AppendToken("*".into())),
                ("-", SciCalcMsg::AppendToken("-".into())),
            ],
            &[
                ("1", SciCalcMsg::AppendToken("1".into())),
                ("2", SciCalcMsg::AppendToken("2".into())),
                ("3", SciCalcMsg::AppendToken("3".into())),
                ("0", SciCalcMsg::AppendToken("0".into())),
                (".", SciCalcMsg::AppendToken(".".into())),
            ],
        ];

        let mut grid = column![].spacing(4).width(Length::Fill);
        for row_items in key_rows {
            let mut r = row![].spacing(4).width(Length::Fill);
            for (lbl, msg) in row_items {
                r = r.push(
                    plan_fmt_btn(
                        tokens,
                        text(*lbl)
                            .size(tokens.fs(11.0))
                            .width(Length::Fill)
                            .align_x(iced::alignment::Horizontal::Center),
                        false,
                        msg.clone(),
                    )
                    .width(Length::Fill),
                );
            }
            grid = grid.push(r);
        }

        let bottom = row![
            plan_fmt_btn(
                tokens,
                text(",")
                    .size(tokens.fs(11.0))
                    .width(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center),
                false,
                SciCalcMsg::AppendToken(",".into()),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("%")
                    .size(tokens.fs(11.0))
                    .width(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center),
                false,
                SciCalcMsg::AppendToken("%".into()),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("+")
                    .size(tokens.fs(11.0))
                    .width(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center),
                false,
                SciCalcMsg::AppendToken("+".into()),
            )
            .width(Length::Fill),
            primary_btn(tokens, "=", SciCalcMsg::EvaluateExpr).width(Length::FillPortion(2)),
        ]
        .spacing(4)
        .width(Length::Fill);

        grid.push(bottom).into()
    }

    fn view_vars<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SciCalcMsg> {
        let add_row = row![
            themed_input(
                tokens,
                "name",
                &self.var_name_input,
                SciCalcMsg::VarNameChanged,
            )
            .width(Length::FillPortion(2)),
            themed_input(
                tokens,
                "value or expr",
                &self.var_val_input,
                SciCalcMsg::VarValueChanged,
            )
            .on_submit(SciCalcMsg::SaveVar)
            .width(Length::FillPortion(3)),
            primary_btn(tokens, "Set", SciCalcMsg::SaveVar),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut list = column![].spacing(5).width(Length::Fill);
        list = list.push(sys_card(
            tokens,
            subnote(tokens, "Built-ins: pi, tau, e, phi, ans, x (graph)"),
        ));

        if self.settings.variables.is_empty() {
            list = list.push(subnote(tokens, "No custom variables saved yet."));
        } else {
            for (name, val) in &self.settings.variables {
                let formatted = format_number(*val, self.settings.num_format, self.settings.precision);
                list = list.push(
                    row![
                        fav_item_btn(
                            tokens,
                            row![
                                text(name.clone())
                                    .size(tokens.fs(12.0))
                                    .color(tokens.accent2(1.0))
                                    .width(Length::Fill),
                                text(formatted).size(tokens.fs(12.0)).color(tokens.fg_main()),
                            ]
                            .spacing(6)
                            .align_y(Alignment::Center),
                            false,
                            SciCalcMsg::InsertVar(name.clone()),
                        )
                        .width(Length::Fill),
                        line_del_btn(tokens, "×", SciCalcMsg::DeleteVar(name.clone())),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
        }

        column![
            add_row,
            themed_scrollable(tokens, container(list).width(Length::Fill))
                .height(Length::Fill)
                .width(Length::Fill),
        ]
        .spacing(8)
        .height(Length::Fill)
        .into()
    }

    fn view_history<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SciCalcMsg> {
        let hdr = row![
            subnote(tokens, format!("{} entries", self.settings.history.len())),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Clear", SciCalcMsg::ClearHistory),
        ]
        .align_y(Alignment::Center);

        let mut list = column![].spacing(5).width(Length::Fill);
        if self.settings.history.is_empty() {
            list = list.push(subnote(tokens, "Evaluation history will appear here."));
        } else {
            for (expr, res) in &self.settings.history {
                list = list.push(
                    fav_item_btn(
                        tokens,
                        row![
                            text(expr.clone())
                                .size(tokens.fs(11.0))
                                .color(tokens.fg_muted())
                                .width(Length::Fill),
                            text(res.clone())
                                .size(tokens.fs(12.0))
                                .font(tokens.mono_font_bold())
                                .color(tokens.fg_main()),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        false,
                        SciCalcMsg::RecallHistory(expr.clone()),
                    )
                    .width(Length::Fill),
                );
            }
        }

        column![
            hdr,
            themed_scrollable(tokens, container(list).width(Length::Fill))
                .height(Length::Fill)
                .width(Length::Fill),
        ]
        .spacing(6)
        .height(Length::Fill)
        .into()
    }

    fn view_options<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SciCalcMsg> {
        let prec_row = sys_card(
            tokens,
            row![
                text("Decimal Precision")
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                plan_fmt_btn(tokens, text("-").size(tokens.fs(11.0)), false, SciCalcMsg::AdjustPrecision(-1)),
                score_badge(tokens, self.settings.precision.to_string()),
                plan_fmt_btn(tokens, text("+").size(tokens.fs(11.0)), false, SciCalcMsg::AdjustPrecision(1)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );

        let toggle_row = |label: &'static str, active: bool, msg: SciCalcMsg| {
            row![
                text(label)
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                toggler(active)
                    .on_toggle(move |_| msg.clone())
                    .style(tokens.toggler_style()),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
        };

        column![
            prec_row,
            toggle_row(
                "Implicit Multiplication (2x, 3(x+1))",
                self.settings.implicit_mul,
                SciCalcMsg::ToggleImplicitMul,
            ),
            toggle_row("Graph Grid", self.settings.show_grid, SciCalcMsg::ToggleShowGrid),
            toggle_row(
                "Graph Axis Labels",
                self.settings.show_labels,
                SciCalcMsg::ToggleShowLabels,
            ),
            toggle_row(
                "Hover Coordinate Trace",
                self.settings.show_trace,
                SciCalcMsg::ToggleShowTrace,
            ),
            line_del_btn(tokens, "Clear Saved Curves", SciCalcMsg::ClearAllCurves),
        ]
        .spacing(8)
        .height(Length::Fill)
        .into()
    }

    fn view_detail_inner<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SciCalcMsg> {
        let tab_bar = row![
            plan_fmt_btn(
                tokens,
                text("Grapher").size(tokens.fs(11.0)),
                !self.detail_settings_open,
                SciCalcMsg::ToggleDetailSettings(false),
            ),
            plan_fmt_btn(
                tokens,
                text("Settings").size(tokens.fs(11.0)),
                self.detail_settings_open,
                SciCalcMsg::ToggleDetailSettings(true),
            ),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "×", SciCalcMsg::ToggleGraphPane),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        if self.detail_settings_open {
            return column![tab_bar, self.view_options(tokens)]
                .spacing(8)
                .height(Length::Fill)
                .width(Length::Fill)
                .into();
        }

        let top_bar = row![
            section_header(tokens, "FUNCTION GRAPHER"),
            Space::new().width(Length::Fill),
            plan_fmt_btn(tokens, text("Auto-Y").size(tokens.fs(10.0)), false, SciCalcMsg::GraphAutoFitY),
            plan_fmt_btn(tokens, text("+").size(tokens.fs(11.0)), false, SciCalcMsg::GraphZoomCenter(0.75)),
            plan_fmt_btn(tokens, text("-").size(tokens.fs(11.0)), false, SciCalcMsg::GraphZoomCenter(1.33)),
            plan_fmt_btn(tokens, text("Reset").size(tokens.fs(10.0)), false, SciCalcMsg::GraphReset),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let canvas = GraphCanvas {
            viewport: self.viewport,
            curves: &self.curves,
            angle_mode: self.settings.angle_mode,
            ans: self.ans,
            vars: &self.settings.variables,
            show_grid: self.settings.show_grid,
            show_labels: self.settings.show_labels,
            show_trace: self.settings.show_trace,
            curve_width: self.settings.curve_width.clamp(1.0, 5.0) as f32,
            samples: self.settings.graph_samples,
            hover_local: self.hover_local,
            bg_color: tokens.bg_recessed(0.92),
            border_color: tokens.selection(0.85),
            grid_color: Color {
                a: 0.12,
                ..tokens.fg_muted()
            },
            axis_color: Color {
                a: 0.42,
                ..tokens.fg_main()
            },
            label_color: tokens.fg_main(),
            trace_color: tokens.accent2(0.45),
            badge_bg: tokens.bg_contrast(0.92),
            font_scale: tokens.font_scale,
        };

        let canvas_frame = sys_card(
            tokens,
            container(Element::new(canvas))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .padding(4)
        .height(Length::Fill);

        let readout = subnote(tokens, self.hover_readout_text());

        let mut legend = column![].spacing(4).width(Length::Fill);
        for (idx, curve) in self.curves.iter().enumerate() {
            let dot_col = CURVE_PALETTE[idx % CURVE_PALETTE.len()];
            let status_txt = if let Some(ref err) = curve.error {
                format!("f{}(x) = {}  ({})", idx + 1, curve.raw, err)
            } else {
                format!("f{}(x) = {}", idx + 1, curve.raw)
            };
            legend = legend.push(
                row![
                    text("●").size(tokens.fs(11.0)).color(dot_col),
                    text(status_txt)
                        .size(tokens.fs(11.0))
                        .color(if curve.error.is_some() {
                            tokens.fg_muted()
                        } else {
                            tokens.fg_main()
                        })
                        .width(Length::Fill),
                    line_del_btn(tokens, "×", SciCalcMsg::RemoveCurve(idx)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        let legend_scroll: Element<'a, SciCalcMsg> = if self.curves.is_empty() {
            legend.into()
        } else {
            themed_scrollable(tokens, legend)
                .height(Length::Fixed(72.0))
                .width(Length::Fill)
                .into()
        };

        let add_curve_row = row![
            themed_input(
                tokens,
                "f(x) = sin(x), x^2, tan(x)...",
                &self.curve_input,
                SciCalcMsg::CurveInputChanged,
            )
            .on_submit(SciCalcMsg::AddCurve)
            .width(Length::Fill),
            primary_btn(tokens, "+ Plot", SciCalcMsg::AddCurve),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        column![tab_bar, top_bar, canvas_frame, readout, legend_scroll, add_curve_row]
            .spacing(6)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }
}

fn strip_curve_prefix(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("y=")
        .or_else(|| t.strip_prefix("y ="))
        .or_else(|| t.strip_prefix("f(x)="))
        .or_else(|| t.strip_prefix("f(x) ="))
        .unwrap_or(t)
        .trim()
}

impl TabModule for SciCalcTab {
    type Message = SciCalcMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "scicalc",
            title: "SciCalc",
            icon: "󰪚",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: self.graph_open,
        }
    }

    fn has_detail_pane(&self) -> bool {
        self.graph_open
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(SCICALC_INPUT_ID)
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            SciCalcMsg::SwitchSubView(sv) => {
                self.sub_view = sv;
                ctx.play_sound("button_click");
                Task::none()
            }
            SciCalcMsg::ToggleGraphPane => {
                self.graph_open = !self.graph_open;
                ctx.play_sound(if self.graph_open {
                    "pane_open"
                } else {
                    "pane_close"
                });
                Task::none()
            }
            SciCalcMsg::CycleAngleMode => {
                self.settings.angle_mode = self.settings.angle_mode.next();
                ctx.play_sound("button_click");
                self.persist_task()
            }
            SciCalcMsg::CycleNumFormat => {
                self.settings.num_format = self.settings.num_format.next();
                if !self.last_expr.is_empty() && self.ans.is_finite() {
                    self.last_result_str = format_number(
                        self.ans,
                        self.settings.num_format,
                        self.settings.precision,
                    );
                }
                ctx.play_sound("button_click");
                self.persist_task()
            }
            SciCalcMsg::ExprInputChanged(val) => {
                self.expr_input = val;
                Task::none()
            }
            SciCalcMsg::AppendToken(tok) => {
                self.expr_input.push_str(&tok);
                Task::none()
            }
            SciCalcMsg::BackspaceExpr => {
                self.expr_input.pop();
                Task::none()
            }
            SciCalcMsg::ClearExpr => {
                self.expr_input.clear();
                self.error_note = None;
                Task::none()
            }
            SciCalcMsg::EvaluateExpr => {
                ctx.play_sound("button_click");
                self.evaluate_current()
            }
            SciCalcMsg::PlotCurrentExpr => {
                let raw = self.expr_input.trim().to_string();
                if !raw.is_empty() {
                    self.add_curve_expr(&raw);
                    self.graph_open = true;
                    ctx.play_sound("pane_open");
                    return self.persist_task();
                } else {
                    self.graph_open = true;
                    ctx.play_sound("pane_open");
                }
                Task::none()
            }
            SciCalcMsg::CopyResult => {
                let val = self.last_result_str.clone();
                if !val.is_empty() {
                    let clip_txt = val.clone();
                    std::thread::spawn(move || {
                        if let Ok(mut child) = std::process::Command::new("wl-copy")
                            .stdin(std::process::Stdio::piped())
                            .spawn()
                        {
                            if let Some(mut stdin) = child.stdin.take() {
                                use std::io::Write;
                                let _ = stdin.write_all(clip_txt.as_bytes());
                            }
                            let _ = child.wait();
                        }
                    });
                    ctx.play_sound("button_click");
                    return iced::clipboard::write(val);
                }
                Task::none()
            }
            SciCalcMsg::CurveInputChanged(val) => {
                self.curve_input = val;
                Task::none()
            }
            SciCalcMsg::AddCurve => {
                let raw = self.curve_input.clone();
                if self.add_curve_expr(&raw) {
                    self.curve_input.clear();
                    self.graph_open = true;
                    ctx.play_sound("button_click");
                    return self.persist_task();
                }
                Task::none()
            }
            SciCalcMsg::RemoveCurve(idx) => {
                if idx < self.settings.saved_curves.len() {
                    self.settings.saved_curves.remove(idx);
                    self.rebuild_curve_asts();
                    ctx.play_sound("destructive_click");
                    return self.persist_task();
                }
                Task::none()
            }
            SciCalcMsg::GraphAutoFitY => {
                self.auto_fit_y();
                ctx.play_sound("button_click");
                Task::none()
            }
            SciCalcMsg::GraphZoomCenter(factor) => {
                self.viewport.zoom_at_pixel(
                    factor,
                    self.hover_size.0 * 0.5,
                    self.hover_size.1 * 0.5,
                    self.hover_size.0,
                    self.hover_size.1,
                );
                Task::none()
            }
            SciCalcMsg::GraphReset => {
                self.viewport = GraphViewport::default();
                ctx.play_sound("button_click");
                Task::none()
            }
            SciCalcMsg::GraphPan {
                dx,
                dy,
                width,
                height,
            } => {
                self.hover_size = (width.max(1.0), height.max(1.0));
                self.viewport.pan_by_pixels(dx, dy, width, height);
                Task::none()
            }
            SciCalcMsg::GraphZoom {
                factor,
                px,
                py,
                width,
                height,
            } => {
                self.hover_size = (width.max(1.0), height.max(1.0));
                self.viewport.zoom_at_pixel(factor, px, py, width, height);
                Task::none()
            }
            SciCalcMsg::GraphHover { pos, width, height } => {
                self.hover_size = (width.max(1.0), height.max(1.0));
                self.hover_local = pos;
                Task::none()
            }
            SciCalcMsg::VarNameChanged(val) => {
                self.var_name_input = val;
                Task::none()
            }
            SciCalcMsg::VarValueChanged(val) => {
                self.var_val_input = val;
                Task::none()
            }
            SciCalcMsg::SaveVar => {
                let name = self.var_name_input.trim().to_lowercase();
                let val_raw = self.var_val_input.trim().to_string();
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !matches!(
                        name.as_str(),
                        "pi" | "tau" | "e" | "phi" | "ans" | "x" | "y"
                    )
                    && !is_known_function(&name);
                if !valid {
                    self.error_note = Some("Invalid or reserved variable name".to_string());
                    return Task::none();
                }
                match self.eval_text(&val_raw) {
                    Ok((_, val, false)) if val.is_finite() => {
                        self.settings.variables.insert(name, val);
                        self.var_name_input.clear();
                        self.var_val_input.clear();
                        self.error_note = None;
                        ctx.play_sound("button_click");
                        self.persist_task()
                    }
                    Ok(_) => {
                        self.error_note = Some("Variable value must be a finite scalar".to_string());
                        Task::none()
                    }
                    Err(e) => {
                        self.error_note = Some(e);
                        Task::none()
                    }
                }
            }
            SciCalcMsg::InsertVar(name) => {
                self.expr_input.push_str(&name);
                self.sub_view = SciSubView::Calc;
                Task::none()
            }
            SciCalcMsg::DeleteVar(name) => {
                self.settings.variables.remove(&name);
                ctx.play_sound("destructive_click");
                self.persist_task()
            }
            SciCalcMsg::RecallHistory(expr) => {
                self.expr_input = expr;
                self.sub_view = SciSubView::Calc;
                Task::none()
            }
            SciCalcMsg::ToggleDetailSettings(open) => {
                self.detail_settings_open = open;
                Task::none()
            }
            SciCalcMsg::ClearHistory => {
                self.settings.history.clear();
                ctx.play_sound("destructive_click");
                self.persist_task()
            }
            SciCalcMsg::AdjustPrecision(delta) => {
                let next = (self.settings.precision as i32 + delta).clamp(1, 14) as usize;
                self.settings.precision = next;
                self.persist_task()
            }
            SciCalcMsg::ToggleImplicitMul => {
                self.settings.implicit_mul = !self.settings.implicit_mul;
                self.rebuild_curve_asts();
                self.persist_task()
            }
            SciCalcMsg::ToggleShowGrid => {
                self.settings.show_grid = !self.settings.show_grid;
                self.persist_task()
            }
            SciCalcMsg::ToggleShowLabels => {
                self.settings.show_labels = !self.settings.show_labels;
                self.persist_task()
            }
            SciCalcMsg::ToggleShowTrace => {
                self.settings.show_trace = !self.settings.show_trace;
                self.persist_task()
            }
            SciCalcMsg::ClearAllCurves => {
                self.settings.saved_curves.clear();
                self.rebuild_curve_asts();
                ctx.play_sound("destructive_click");
                self.persist_task()
            }
            SciCalcMsg::Persisted => Task::none(),
        }
    }

    fn on_event(&mut self, event: &BusEvent, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(false)) = event {
            self.storage.flush();
        }
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.storage.flush();
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let hdr_row = row![
            section_header(tokens, "SCIENTIFIC CALC"),
            Space::new().width(Length::Fill),
            score_badge(
                tokens,
                format!("M: {}", format_number(self.ans, self.settings.num_format, 4))
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let top_bar = row![
            plan_fmt_btn(
                tokens,
                text(self.settings.angle_mode.label()).size(tokens.fs(10.0)),
                false,
                SciCalcMsg::CycleAngleMode,
            ),
            plan_fmt_btn(
                tokens,
                text(self.settings.num_format.label()).size(tokens.fs(10.0)),
                false,
                SciCalcMsg::CycleNumFormat,
            ),
            Space::new().width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Graph").size(tokens.fs(10.0)),
                self.graph_open,
                SciCalcMsg::ToggleGraphPane,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let sub_tabs = row![
            plan_fmt_btn(
                tokens,
                text("Calc").size(tokens.fs(11.0)),
                self.sub_view == SciSubView::Calc,
                SciCalcMsg::SwitchSubView(SciSubView::Calc),
            ),
            plan_fmt_btn(
                tokens,
                text("Vars").size(tokens.fs(11.0)),
                self.sub_view == SciSubView::Vars,
                SciCalcMsg::SwitchSubView(SciSubView::Vars),
            ),
            plan_fmt_btn(
                tokens,
                text("Hist").size(tokens.fs(11.0)),
                self.sub_view == SciSubView::Hist,
                SciCalcMsg::SwitchSubView(SciSubView::Hist),
            ),
            plan_fmt_btn(
                tokens,
                text("Opts").size(tokens.fs(11.0)),
                self.sub_view == SciSubView::Opts,
                SciCalcMsg::SwitchSubView(SciSubView::Opts),
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let status_line = if let Some(ref err) = self.error_note {
            text(err.clone())
                .size(tokens.fs(11.0))
                .color(tokens.accent2(1.0))
        } else if !self.last_expr.is_empty() {
            text(self.last_expr.clone())
                .size(tokens.fs(11.0))
                .color(tokens.fg_muted())
        } else {
            text("Enter expression (e.g. sin(pi/4), 5!, ncr(6,2))")
                .size(tokens.fs(11.0))
                .color(tokens.fg_muted())
        };

        let result_row = row![
            plan_fmt_btn(
                tokens,
                text("Copy").size(tokens.fs(11.0)),
                false,
                SciCalcMsg::CopyResult,
            ),
            text(self.last_result_str.clone())
                .size(tokens.fs(20.0))
                .font(tokens.mono_font_bold())
                .color(tokens.accent2(1.0))
                .width(Length::Fill)
                .align_x(iced::alignment::Horizontal::Right),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let expr_row = row![
            themed_input(
                tokens,
                "Expression or a = expr...",
                &self.expr_input,
                SciCalcMsg::ExprInputChanged,
            )
            .id(WidgetId::new(SCICALC_INPUT_ID))
            .on_submit(SciCalcMsg::EvaluateExpr)
            .width(Length::Fill),
            primary_btn(tokens, "=", SciCalcMsg::EvaluateExpr),
            plan_fmt_btn(
                tokens,
                text("Plot").size(tokens.fs(11.0)),
                false,
                SciCalcMsg::PlotCurrentExpr,
            ),
        ]
        .spacing(5)
        .align_y(Alignment::Center);

        let display_card = sys_card(
            tokens,
            column![status_line, expr_row, result_row].spacing(6),
        );

        let body: Element<'a, SciCalcMsg> = match self.sub_view {
            SciSubView::Calc => self.view_keypad(tokens),
            SciSubView::Vars => self.view_vars(tokens),
            SciSubView::Hist => self.view_history(tokens),
            SciSubView::Opts => self.view_options(tokens),
        };

        column![hdr_row, top_bar, sub_tabs, display_card, body]
            .spacing(8)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        if !self.graph_open {
            return None;
        }
        Some(self.view_detail_inner(tokens))
    }

    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        if self.graph_open {
            row![
                container(TabModule::view(self, tokens)).width(Length::FillPortion(1)),
                container(self.view_detail_inner(tokens)).width(Length::FillPortion(1)),
            ]
            .spacing(12)
            .height(Length::Fill)
            .into()
        } else {
            TabModule::view(self, tokens)
        }
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {
        self.storage.flush();
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(SciCalcTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_scicalc_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_scicalc_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("scicalc.json")
    }

    fn eval_scalar(expr: &str, mode: AngleMode, vars: &BTreeMap<String, f64>) -> f64 {
        let ast = parse_expression(expr, true).unwrap();
        let ctx = EvalCtx {
            angle_mode: mode,
            ans: 10.0,
            x: None,
            vars,
        };
        ctx.eval(&ast).unwrap()
    }

    #[test]
    fn ast_precedence_implicit_mul_and_angle_modes_rad_deg_grad() {
        let vars = BTreeMap::new();
        // Unary minus binds looser than exponentiation: -2^2 == -4
        assert!((eval_scalar("-2^2", AngleMode::Rad, &vars) - (-4.0)).abs() < 1e-12);
        // Right-associative power: 2^3^2 == 512
        assert!((eval_scalar("2^3^2", AngleMode::Rad, &vars) - 512.0).abs() < 1e-12);
        // Implicit multiplication: 2(3+4) == 14, 2pi
        assert!((eval_scalar("2(3+4)", AngleMode::Rad, &vars) - 14.0).abs() < 1e-12);
        assert!((eval_scalar("2pi", AngleMode::Rad, &vars) - TAU).abs() < 1e-12);

        // Angle modes: RAD, DEG, GRAD
        assert!((eval_scalar("sin(pi/2)", AngleMode::Rad, &vars) - 1.0).abs() < 1e-12);
        assert!((eval_scalar("sin(90)", AngleMode::Deg, &vars) - 1.0).abs() < 1e-12);
        assert!((eval_scalar("sin(100)", AngleMode::Grad, &vars) - 1.0).abs() < 1e-12);
        assert!((eval_scalar("asin(1)", AngleMode::Deg, &vars) - 90.0).abs() < 1e-12);
        assert!((eval_scalar("atan(1)", AngleMode::Grad, &vars) - 50.0).abs() < 1e-12);
    }

    #[test]
    fn gamma_factorial_combinatorics_and_gcd_lcm() {
        let vars = BTreeMap::new();
        assert!((eval_scalar("5!", AngleMode::Rad, &vars) - 120.0).abs() < 1e-12);
        assert!((eval_scalar("gamma(5)", AngleMode::Rad, &vars) - 24.0).abs() < 1e-10);
        // Gamma(0.5) == sqrt(pi)
        assert!((eval_scalar("gamma(0.5)", AngleMode::Rad, &vars) - PI.sqrt()).abs() < 1e-10);
        // Continuous factorial: (0.5)! == sqrt(pi)/2
        assert!((eval_scalar("0.5!", AngleMode::Rad, &vars) - PI.sqrt() * 0.5).abs() < 1e-10);
        assert!(eval_scalar("(-1)!", AngleMode::Rad, &vars).is_nan());

        assert!((eval_scalar("ncr(6, 2)", AngleMode::Rad, &vars) - 15.0).abs() < 1e-12);
        assert!((eval_scalar("npr(5, 2)", AngleMode::Rad, &vars) - 20.0).abs() < 1e-12);
        assert!((eval_scalar("gcd(48, 18)", AngleMode::Rad, &vars) - 6.0).abs() < 1e-12);
        assert!((eval_scalar("lcm(12, 18)", AngleMode::Rad, &vars) - 36.0).abs() < 1e-12);
        assert!((eval_scalar("log(2, 1024)", AngleMode::Rad, &vars) - 10.0).abs() < 1e-12);
    }

    #[test]
    fn number_formatting_norm_sci_eng_and_variables_persistence() {
        assert_eq!(format_number(1e-16, NumFormat::Normal, 6), "0");
        assert_eq!(format_number(1234.5, NumFormat::Normal, 4), "1234.5");
        assert_eq!(format_number(1234.5, NumFormat::Sci, 2), "1.23e3");
        assert_eq!(format_number(12345.0, NumFormat::Eng, 2), "12.35e+3");

        let path = temp_scicalc_file("vars");
        let storage = ModuleStorage::at_path(path.clone(), false).with_debounce(5000);
        let mut tab = SciCalcTab::with_storage(storage);
        tab.expr_input = "alpha = 42".to_string();
        let _ = tab.evaluate_current();
        tab.expr_input = "2alpha + 8".to_string();
        let _ = tab.evaluate_current();
        assert_eq!(tab.last_result_str, "92");
        TabModule::shutdown(&mut tab);

        let reloaded = SciCalcTab::with_storage(ModuleStorage::at_path(path.clone(), false));
        assert_eq!(reloaded.settings.variables.get("alpha"), Some(&42.0));
        assert_eq!(reloaded.settings.history[0], ("2alpha + 8".into(), "92".into()));

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn graph_asymptote_detection_splits_tan_and_reciprocal_and_pan_zoom() {
        let vars = BTreeMap::new();
        let mut vp = GraphViewport::default();

        // 1/x has a vertical asymptote at x=0 across [-10, 10]
        let recip = parse_expression("1/x", true).unwrap();
        let polys = sample_curve_polylines(&recip, vp, 400.0, 260.0, 200, AngleMode::Rad, 0.0, &vars);
        assert!(
            polys.len() >= 2,
            "1/x must split across x=0 asymptote (got {} segments)",
            polys.len()
        );

        // tan(x) has multiple vertical asymptotes across [-10, 10]
        let tan_ast = parse_expression("tan(x)", true).unwrap();
        let tan_polys =
            sample_curve_polylines(&tan_ast, vp, 400.0, 260.0, 400, AngleMode::Rad, 0.0, &vars);
        assert!(
            tan_polys.len() >= 5,
            "tan(x) must split at pi/2 + k*pi asymptotes (got {} segments)",
            tan_polys.len()
        );

        // Pan & zoom math preserves world point under cursor
        let (wx_before, wy_before) = vp.screen_to_world(100.0, 65.0, 400.0, 260.0);
        vp.zoom_at_pixel(0.5, 100.0, 65.0, 400.0, 260.0);
        let (wx_after, wy_after) = vp.screen_to_world(100.0, 65.0, 400.0, 260.0);
        assert!((wx_before - wx_after).abs() < 1e-9);
        assert!((wy_before - wy_after).abs() < 1e-9);
    }
}
