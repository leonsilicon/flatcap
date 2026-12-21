//! A fast look at one `.rs` file, token by token, for the resolution rules' first pass: every crate name
//! and `crate::` name the file might refer to, the `mod x;` files it leads to, and the names that its
//! top level is sure to declare.
//!
//! The first pass only decides that a file has nothing to report. It errs one way: a reference may be
//! listed that is none, a declaration may be left out, and `unsure` is set for anything it does not
//! follow. Whatever is then not provably fine is parsed with syn and judged by `resolve.rs`.

use memchr::{memchr, memchr2, memmem};
use rustc_hash::FxHashSet;

#[derive(Debug, Default)]
pub struct Scan<'t> {
    /// Something here needs a real parser: an unbalanced bracket, `#[cfg_attr(…, path = "…")]`, ….
    pub unsure: bool,
    /// Each distinct first segment of a path.
    pub roots: Vec<Root<'t>>,
    /// Each distinct `name` of `crate::name`.
    pub crate_names: Vec<(&'t str, bool)>,
    pub mods: Vec<Mod<'t>>,
    /// The inline modules that hold a `mod x;`, outermost first.
    pub inlines: Vec<Inline<'t>>,
    pub declared: Vec<Declared<'t>>,
    /// The paths that the file's own module imports with `path::*`.
    pub globs: Vec<Vec<&'t str>>,
    /// Macros under `#[macro_export]`, which are names of the crate root wherever they are written. Not
    /// those in an inline module that some builds leave out.
    pub exported_macros: Vec<&'t str>,
    /// The file has a `#![cfg(…)]` other than `test`: it may be empty.
    pub conditional: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Root<'t> {
    pub name: &'t str,
    /// `::name`, which only the extern prelude can supply.
    pub external: bool,
    /// Under `#[cfg(test)]` or `#[test]`.
    pub test: bool,
    /// In the file's own module, not in an inline one: `declared` is in scope.
    pub top: bool,
}

/// `mod name;`.
#[derive(Debug)]
pub struct Mod<'t> {
    pub name: &'t str,
    pub path: Option<&'t str>,
    pub test: bool,
    /// Under a `#[cfg(…)]` other than `test`: it may not exist.
    pub conditional: bool,
    /// The innermost inline module around it, as an index into `inlines`.
    pub inside: Option<usize>,
}

#[derive(Debug)]
pub struct Inline<'t> {
    pub name: &'t str,
    pub path: Option<&'t str>,
    pub inside: Option<usize>,
}

/// A name that the file's own module declares.
#[derive(Debug)]
pub struct Declared<'t> {
    pub name: &'t str,
    /// `use name::{self}` and `extern crate name`, which only pass on the crate of that name.
    pub from_itself: bool,
    /// `use crate::name`, which declares nothing new at the crate root.
    pub from_root: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'t> {
    /// An identifier or keyword, with `r#` removed; `raw` when it had one.
    Ident {
        name: &'t str,
        raw: bool,
    },
    /// `::`
    Separator,
    Open(u8),
    Close(u8),
    /// The text between the quotes of a plain string without escapes.
    Text(&'t str),
    /// Any other literal, or a lifetime.
    Literal,
    /// Any other character; `..`, `...` and `..=` are one `~`, which Rust does not use.
    Punct(u8),
    End,
}

/// What came before a token, as far as it matters to paths.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Before {
    /// The last segment of a path, so `::` continues it.
    Segment,
    /// `::`; `leading` when it may start a path.
    Separator {
        leading: bool,
    },
    /// `.`, before a field or a method.
    Dot,
    Other,
}

/// Words that can be neither the name in `name!(…)` nor a segment of a path. A word that is a keyword
/// only in places (`raw`, `safe`, `union`) can be both.
fn is_keyword(name: &str) -> bool {
    const KEYWORDS: [&str; 34] = [
        "as", "async", "await", "break", "const", "continue", "do", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "static", "struct", "trait", "true", "type", "unsafe",
        "use", "where",
    ];
    (2..=8).contains(&name.len())
        && (KEYWORDS.binary_search(&name).is_ok() || matches!(name, "while" | "yield"))
}

/// The bytes of identifiers and numbers. Any other than ASCII is taken for a letter.
const IDENT: [bool; 256] = {
    let mut table = [false; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = (byte as u8).is_ascii_alphanumeric() || byte == b'_' as usize || byte >= 0x80;
        byte += 1;
    }
    table
};

fn ident_byte(byte: u8) -> bool {
    IDENT[byte as usize]
}

struct Lexer<'t> {
    text: &'t str,
    bytes: &'t [u8],
    at: usize,
    /// An unterminated comment or literal.
    broken: bool,
}

impl<'t> Lexer<'t> {
    fn byte(&self, at: usize) -> u8 {
        self.bytes.get(at).copied().unwrap_or(0)
    }

    /// Skips white space and comments.
    fn trivia(&mut self) {
        loop {
            match self.byte(self.at) {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => self.at += 1,
                b'/' if self.byte(self.at + 1) == b'/' => {
                    self.at = memchr(b'\n', &self.bytes[self.at..])
                        .map_or(self.bytes.len(), |n| self.at + n + 1);
                }
                b'/' if self.byte(self.at + 1) == b'*' => {
                    let mut depth = 1;
                    self.at += 2;
                    while depth > 0 {
                        let Some(n) = memchr2(b'*', b'/', &self.bytes[self.at..]) else {
                            self.at = self.bytes.len();
                            self.broken = true;
                            return;
                        };
                        self.at += n;
                        match (self.byte(self.at), self.byte(self.at + 1)) {
                            (b'*', b'/') => {
                                depth -= 1;
                                self.at += 2;
                            }
                            (b'/', b'*') => {
                                depth += 1;
                                self.at += 2;
                            }
                            _ => self.at += 1,
                        }
                    }
                }
                // Rust's other white space: NEL, the direction marks and the line and paragraph separators.
                0xc2 if self.byte(self.at + 1) == 0x85 => self.at += 2,
                0xe2 if self.byte(self.at + 1) == 0x80
                    && matches!(self.byte(self.at + 2), 0x8e | 0x8f | 0xa8 | 0xa9) =>
                {
                    self.at += 3
                }
                _ => return,
            }
        }
    }

    /// The body of a string whose opening quote was just read.
    fn string(&mut self) -> Token<'t> {
        let start = self.at;
        let mut plain = true;
        loop {
            let Some(n) = memchr2(b'"', b'\\', &self.bytes[self.at..]) else {
                self.at = self.bytes.len();
                self.broken = true;
                return Token::Literal;
            };
            self.at += n;
            if self.bytes[self.at] == b'"' {
                self.at += 1;
                return if plain {
                    Token::Text(&self.text[start..self.at - 1])
                } else {
                    Token::Literal
                };
            }
            plain = false;
            self.at = (self.at + 2).min(self.bytes.len());
        }
    }

    /// `"…"` or `#"…"#` with any number of `#`, after the `r`. False when it is neither.
    fn raw_string(&mut self) -> bool {
        let mut hashes = 0;
        while self.byte(self.at + hashes) == b'#' {
            hashes += 1;
        }
        if self.byte(self.at + hashes) != b'"' {
            return false;
        }
        self.at += hashes + 1;
        loop {
            let Some(n) = memchr(b'"', &self.bytes[self.at..]) else {
                self.at = self.bytes.len();
                self.broken = true;
                return true;
            };
            self.at += n + 1;
            let rest = &self.bytes[self.at..];
            if rest.len() >= hashes && rest[..hashes].iter().all(|b| *b == b'#') {
                self.at += hashes;
                return true;
            }
        }
    }

    /// A character literal or a lifetime, after the quote.
    fn quote(&mut self) {
        if self.byte(self.at) == b'\\' {
            self.at += 2;
            match memchr(b'\'', self.bytes.get(self.at..).unwrap_or_default()) {
                Some(n) => self.at += n + 1,
                None => {
                    self.at = self.bytes.len();
                    self.broken = true;
                }
            }
            return;
        }
        let width = self.text[self.at..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        if width > 0 && self.byte(self.at + width) == b'\'' {
            self.at += width + 1;
            return;
        }
        while ident_byte(self.byte(self.at)) {
            self.at += 1;
        }
    }

    fn next(&mut self) -> Token<'t> {
        self.trivia();
        let Some(&byte) = self.bytes.get(self.at) else {
            return Token::End;
        };
        let start = self.at;
        self.at += 1;
        match byte {
            b'0'..=b'9' => {
                while ident_byte(self.byte(self.at)) {
                    self.at += 1;
                }
                Token::Literal
            }
            _ if ident_byte(byte) => {
                while ident_byte(self.byte(self.at)) {
                    self.at += 1;
                }
                let name = &self.text[start..self.at];
                match self.byte(self.at) {
                    b'"' | b'#' if matches!(name, "r" | "br" | "cr") => {
                        if self.raw_string() {
                            return Token::Literal;
                        }
                        if name == "r" && ident_byte(self.byte(self.at + 1)) {
                            self.at += 1;
                            let start = self.at;
                            while ident_byte(self.byte(self.at)) {
                                self.at += 1;
                            }
                            return Token::Ident {
                                name: &self.text[start..self.at],
                                raw: true,
                            };
                        }
                    }
                    b'"' if matches!(name, "b" | "c") => {
                        self.at += 1;
                        self.string();
                        return Token::Literal;
                    }
                    b'\'' if name == "b" => {
                        self.at += 1;
                        self.quote();
                        return Token::Literal;
                    }
                    _ => {}
                }
                Token::Ident { name, raw: false }
            }
            b'"' => self.string(),
            b'\'' => {
                self.quote();
                Token::Literal
            }
            b':' if self.byte(self.at) == b':' => {
                self.at += 1;
                Token::Separator
            }
            b'.' if self.byte(self.at) == b'.' => {
                while self.byte(self.at) == b'.' {
                    self.at += 1;
                }
                Token::Punct(b'~')
            }
            b'(' | b'[' | b'{' => Token::Open(byte),
            b')' | b']' | b'}' => Token::Close(byte),
            _ => Token::Punct(byte),
        }
    }

    fn peek(&mut self) -> Token<'t> {
        let at = self.at;
        let token = self.next();
        self.at = at;
        token
    }

    fn at_separator(&mut self) -> bool {
        self.trivia();
        self.byte(self.at) == b':' && self.byte(self.at + 1) == b':'
    }
}

/// What the attributes on one item say.
#[derive(Clone, Copy, Default)]
struct Attributes<'t> {
    test: bool,
    /// A `cfg` that says anything but `test`.
    conditional: bool,
    path: Option<&'t str>,
    exported: bool,
}

struct Module {
    test: bool,
    conditional: bool,
    inline: usize,
}

struct Scanner<'t> {
    lexer: Lexer<'t>,
    scan: Scan<'t>,
    seen: FxHashSet<Root<'t>>,
    seen_crate: FxHashSet<(&'t str, bool)>,
    /// The inline modules around the current position.
    modules: Vec<Module>,
    /// The path to the `use` leaf being read.
    path: Vec<&'t str>,
    file_test: bool,
    test: bool,
}

/// Trees of `use` nested deeper than this are left to syn.
const DEEPEST_USE: usize = 32;

impl<'t> Scanner<'t> {
    fn in_test(&self) -> bool {
        self.test || self.modules.last().map_or(self.file_test, |m| m.test)
    }

    fn in_conditional(&self) -> bool {
        self.modules.last().is_some_and(|m| m.conditional)
    }

    fn root(&mut self, name: &'t str, external: bool) {
        let root = Root {
            name,
            external,
            test: self.in_test(),
            top: self.modules.is_empty(),
        };
        if self.seen.insert(root) {
            self.scan.roots.push(root);
        }
    }

    fn crate_name(&mut self, name: &'t str) {
        let found = (name, self.in_test());
        if self.seen_crate.insert(found) {
            self.scan.crate_names.push(found);
        }
    }

    fn declare(&mut self, name: &'t str) {
        if self.modules.is_empty() {
            self.scan.declared.push(Declared {
                name,
                from_itself: false,
                from_root: false,
            });
        }
    }

    /// Skips to the end of the group whose opening bracket was just read.
    fn skip_group(&mut self) {
        let mut depth = 1;
        while depth > 0 {
            match self.lexer.next() {
                Token::Open(_) => depth += 1,
                Token::Close(_) => depth -= 1,
                Token::End => {
                    self.scan.unsure = true;
                    return;
                }
                _ => {}
            }
        }
    }

    /// Handles one token of code: records the path or `use` tree it starts, and skips the arguments of a
    /// macro, which syn does not look into either.
    fn code(&mut self, token: Token<'t>, before: Before) -> Before {
        match token {
            Token::Ident { name, raw } => {
                match name {
                    "use" if !raw => {
                        self.use_item(false);
                        return Before::Other;
                    }
                    "extern" if !raw => {
                        self.extern_crate(false);
                        return Before::Other;
                    }
                    _ => {}
                }
                // Most words are followed by neither `::` nor `!`, and are then no path or macro.
                self.lexer.trivia();
                if !matches!(self.lexer.byte(self.lexer.at), b':' | b'!') {
                    return Before::Segment;
                }
                if !raw && is_keyword(name) {
                    return Before::Other;
                }
                let first = match before {
                    Before::Separator { leading } => leading,
                    Before::Dot => false,
                    _ => true,
                };
                if first && self.lexer.at_separator() {
                    if name == "crate" && !raw {
                        self.lexer.next();
                        match self.lexer.peek() {
                            Token::Ident { name, .. } => {
                                self.lexer.next();
                                self.crate_name(name);
                            }
                            _ => return Before::Separator { leading: false },
                        }
                    } else {
                        self.root(name, matches!(before, Before::Separator { .. }));
                    }
                }
                self.macro_arguments();
                Before::Segment
            }
            Token::Separator => Before::Separator {
                leading: before != Before::Segment,
            },
            Token::Punct(b'.') => Before::Dot,
            _ => Before::Other,
        }
    }

    /// After a name: skips `!(…)`.
    fn macro_arguments(&mut self) {
        self.lexer.trivia();
        if self.lexer.byte(self.lexer.at) != b'!' || self.lexer.byte(self.lexer.at + 1) == b'=' {
            return;
        }
        let at = self.lexer.at;
        self.lexer.at += 1;
        match self.lexer.next() {
            Token::Open(_) => self.skip_group(),
            _ => self.lexer.at = at,
        }
    }

    /// After `extern`: `crate name as alias`. False when it is something else, with nothing read.
    fn extern_crate(&mut self, declares: bool) -> bool {
        let at = self.lexer.at;
        if !matches!(
            self.lexer.next(),
            Token::Ident {
                name: "crate",
                raw: false
            }
        ) {
            self.lexer.at = at;
            return false;
        }
        let Token::Ident { name, .. } = self.lexer.next() else {
            self.scan.unsure = true;
            return true;
        };
        self.root(name, true);
        let mut declared = name;
        if matches!(
            self.lexer.peek(),
            Token::Ident {
                name: "as",
                raw: false
            }
        ) {
            self.lexer.next();
            match self.lexer.next() {
                Token::Ident { name, .. } => declared = name,
                _ => self.scan.unsure = true,
            }
        }
        if declares && self.modules.is_empty() {
            self.scan.declared.push(Declared {
                name: declared,
                from_itself: declared == name,
                from_root: false,
            });
        }
        true
    }

    /// After `use`: the tree, up to its `;`.
    fn use_item(&mut self, declares: bool) {
        // `impl Trait + use<'a, T>` captures generics; it imports nothing.
        if self.lexer.peek() == Token::Punct(b'<') {
            return;
        }
        let leading = self.lexer.at_separator();
        if leading {
            self.lexer.next();
        }
        self.use_tree(leading, declares && self.modules.is_empty(), 0);
        if self.lexer.next() != Token::Punct(b';') {
            self.scan.unsure = true;
        }
    }

    /// One tree below `self.path`, which it leaves as it was.
    fn use_tree(&mut self, leading: bool, declares: bool, depth: usize) {
        let length = self.path.len();
        self.use_branch(leading, declares, depth);
        self.path.truncate(length);
    }

    fn use_branch(&mut self, mut leading: bool, declares: bool, depth: usize) {
        if depth > DEEPEST_USE {
            self.scan.unsure = true;
            return;
        }
        loop {
            match self.lexer.next() {
                Token::Open(b'{') => loop {
                    match self.lexer.peek() {
                        Token::Close(b'}') => {
                            self.lexer.next();
                            return;
                        }
                        Token::Punct(b',') => {
                            self.lexer.next();
                        }
                        Token::End => {
                            self.scan.unsure = true;
                            return;
                        }
                        _ => {
                            self.use_tree(leading, declares, depth + 1);
                            if self.scan.unsure {
                                return;
                            }
                        }
                    }
                },
                Token::Punct(b'*') => {
                    if declares && !leading {
                        self.scan.globs.push(self.path.clone());
                    }
                    return;
                }
                Token::Separator if self.path.is_empty() => leading = true,
                Token::Ident { name, raw } => {
                    let more = self.lexer.at_separator();
                    // `a::{self}` names `a` itself.
                    let itself = name == "self" && !raw && !self.path.is_empty() && !more;
                    if !itself {
                        match self.path.as_slice() {
                            [] if name != "crate" || leading => self.root(name, leading),
                            ["crate"] if !leading => self.crate_name(name),
                            _ => {}
                        }
                        self.path.push(name);
                    }
                    if more {
                        self.lexer.next();
                        continue;
                    }
                    let last = self.path.last().copied().unwrap_or(name);
                    let mut declared = last;
                    if matches!(
                        self.lexer.peek(),
                        Token::Ident {
                            name: "as",
                            raw: false
                        }
                    ) {
                        self.lexer.next();
                        match self.lexer.next() {
                            Token::Ident { name, .. } => declared = name,
                            _ => self.scan.unsure = true,
                        }
                    }
                    if declares && declared != "_" {
                        self.scan.declared.push(Declared {
                            name: declared,
                            from_itself: self.path.first() == Some(&declared),
                            from_root: self.path.len() == 2
                                && self.path[0] == "crate"
                                && last == declared,
                        });
                    }
                    return;
                }
                _ => {
                    self.scan.unsure = true;
                    return;
                }
            }
        }
    }

    /// An attribute, after its `#` and any `!`.
    fn attribute(&mut self, attributes: &mut Attributes<'t>) {
        if self.lexer.next() != Token::Open(b'[') {
            self.scan.unsure = true;
            return;
        }
        let start = self.lexer.at;
        let mut depth = 1;
        let mut before = Before::Other;
        while depth > 0 {
            let token = self.lexer.next();
            match token {
                Token::Open(_) => depth += 1,
                Token::Close(_) => depth -= 1,
                Token::End => {
                    self.scan.unsure = true;
                    return;
                }
                _ => {}
            }
            before = self.code(token, before);
        }
        let mut inner = Lexer {
            text: self.lexer.text,
            bytes: &self.lexer.bytes[..self.lexer.at - 1],
            at: start,
            broken: false,
        };
        let Token::Ident { name, .. } = inner.next() else {
            return;
        };
        let word =
            |token: Token, word: &str| matches!(token, Token::Ident { name, .. } if name == word);
        match name {
            "test" | "bench" => attributes.test |= inner.next() == Token::End,
            "cfg" => {
                if inner.next() != Token::Open(b'(') {
                    return;
                }
                let mut token = inner.next();
                // `all(test, …)` holds only for tests, whatever follows.
                let all = word(token, "all");
                if all {
                    inner.next();
                    token = inner.next();
                }
                let end = inner.next();
                let test =
                    word(token, "test") && matches!(end, Token::Close(_) | Token::Punct(b','));
                attributes.test |= test;
                attributes.conditional |= all || !test || !matches!(end, Token::Close(_));
            }
            "path" => match (inner.next(), inner.next()) {
                (Token::Punct(b'='), Token::Text(path)) => attributes.path = Some(path),
                _ => self.scan.unsure = true,
            },
            "macro_export" => attributes.exported = true,
            // These change where modules are, or which crates exist.
            "cfg_attr" | "feature" | "register_tool" => {
                let bytes = &self.lexer.bytes[start..self.lexer.at];
                self.scan.unsure |= name == "register_tool"
                    || memmem::find(bytes, b"path").is_some()
                    || memmem::find(bytes, b"rustc_private").is_some();
            }
            _ => {}
        }
    }

    /// The rest of an item: up to the `;` or the closing brace that ends it.
    fn item_rest(&mut self) {
        let mut depth = 0usize;
        let mut before = Before::Other;
        loop {
            let token = self.lexer.next();
            match token {
                Token::Open(_) => depth += 1,
                Token::Close(close) => {
                    let Some(outer) = depth.checked_sub(1) else {
                        self.scan.unsure = true;
                        return;
                    };
                    depth = outer;
                    if depth == 0 && close == b'}' {
                        return;
                    }
                }
                Token::Punct(b';') if depth == 0 => return,
                Token::End => {
                    self.scan.unsure = true;
                    return;
                }
                _ => {}
            }
            before = self.code(token, before);
            if self.scan.unsure {
                return;
            }
        }
    }

    /// `mod`, after the keyword.
    fn module(&mut self, attributes: Attributes<'t>) {
        let Token::Ident { name, .. } = self.lexer.next() else {
            self.scan.unsure = true;
            return;
        };
        self.declare(name);
        let inside = self.modules.last().map(|module| module.inline);
        match self.lexer.next() {
            Token::Punct(b';') => {
                let test = self.in_test();
                self.scan.mods.push(Mod {
                    name,
                    path: attributes.path,
                    test,
                    conditional: attributes.conditional || self.in_conditional(),
                    inside,
                });
            }
            Token::Open(b'{') => {
                let test = self.in_test();
                let conditional = attributes.conditional || self.in_conditional();
                self.scan.inlines.push(Inline {
                    name,
                    path: attributes.path,
                    inside,
                });
                self.modules.push(Module {
                    test,
                    conditional,
                    inline: self.scan.inlines.len() - 1,
                });
            }
            _ => self.scan.unsure = true,
        }
    }

    /// The items of the file and of its inline modules.
    fn items(&mut self) {
        let mut attributes = Attributes::default();
        while !self.scan.unsure {
            self.test = attributes.test;
            let token = self.lexer.next();
            match token {
                Token::End => {
                    self.scan.unsure |= !self.modules.is_empty();
                    return;
                }
                Token::Punct(b'#') => {
                    if self.lexer.peek() == Token::Punct(b'!') {
                        self.lexer.next();
                        let mut own = Attributes::default();
                        self.attribute(&mut own);
                        match self.modules.last_mut() {
                            Some(module) => {
                                module.test |= own.test;
                                module.conditional |= own.conditional;
                            }
                            None => {
                                self.file_test |= own.test;
                                self.scan.conditional |= own.conditional;
                            }
                        }
                        // `#![path]` moves where an inline module's files are.
                        self.scan.unsure |= own.path.is_some();
                    } else {
                        self.attribute(&mut attributes);
                    }
                    continue;
                }
                Token::Close(b'}') => {
                    if self.modules.pop().is_none() {
                        self.scan.unsure = true;
                    }
                }
                Token::Punct(b';') => {}
                Token::Ident { name, raw: false } => match name {
                    "pub" => {
                        if self.lexer.peek() == Token::Open(b'(') {
                            // `pub(in crate::a)`, or the first field of nothing at all.
                            self.lexer.next();
                            self.skip_group();
                        }
                        continue;
                    }
                    "unsafe" | "async" => continue,
                    // Keywords only before another word: `default impl`, `safe fn`, `union Name`.
                    "default" | "safe" | "auto" | "gen" | "union"
                        if !matches!(self.lexer.peek(), Token::Ident { .. }) =>
                    {
                        self.other(token)
                    }
                    "default" | "safe" | "auto" | "gen" => continue,
                    "extern" => {
                        if !self.extern_crate(true) {
                            // `extern "C"` before `fn` or a block.
                            if matches!(self.lexer.peek(), Token::Text(_) | Token::Literal) {
                                self.lexer.next();
                            }
                            if self.lexer.peek() == Token::Open(b'{') {
                                self.item_rest();
                            } else {
                                continue;
                            }
                        }
                    }
                    "use" => self.use_item(true),
                    "mod" => self.module(attributes),
                    "macro_rules" if self.lexer.peek() == Token::Punct(b'!') => {
                        self.macro_rules(attributes)
                    }
                    "const" => match self.lexer.peek() {
                        Token::Ident {
                            name: "fn" | "unsafe" | "async" | "extern" | "safe",
                            raw: false,
                        } => continue,
                        Token::Ident { name, .. } => {
                            self.declare(name);
                            self.item_rest();
                        }
                        _ => self.item_rest(),
                    },
                    "static" | "fn" | "struct" | "enum" | "trait" | "type" | "union" => {
                        if matches!(
                            self.lexer.peek(),
                            Token::Ident {
                                name: "mut",
                                raw: false
                            }
                        ) {
                            self.lexer.next();
                        }
                        if let Token::Ident { name, .. } = self.lexer.peek() {
                            self.declare(name);
                        }
                        self.item_rest();
                    }
                    "impl" => self.item_rest(),
                    _ => self.other(token),
                },
                _ => self.other(token),
            }
            attributes = Attributes::default();
        }
    }

    /// `macro_rules! name { … }`, after the first word.
    fn macro_rules(&mut self, attributes: Attributes<'t>) {
        let (bang, name, open) = (self.lexer.next(), self.lexer.next(), self.lexer.next());
        match (bang, name, open) {
            (Token::Punct(b'!'), Token::Ident { name, .. }, Token::Open(_)) => {
                self.declare(name);
                if attributes.exported && !self.in_conditional() {
                    self.scan.exported_macros.push(name);
                }
                self.skip_group();
            }
            _ => self.scan.unsure = true,
        }
    }

    /// Between items: a macro call, or what is left of an item that a `}` seemed to end.
    fn other(&mut self, token: Token<'t>) {
        let mut token = token;
        let mut before = Before::Other;
        loop {
            match token {
                Token::Open(_) => {
                    self.group();
                    return;
                }
                Token::Close(_) => {
                    self.scan.unsure = true;
                    return;
                }
                _ => before = self.code(token, before),
            }
            if matches!(before, Before::Other | Before::Dot) {
                return;
            }
            // A path goes on; anything else is looked at as an item again.
            if before == Before::Segment && !self.lexer.at_separator() {
                return;
            }
            token = self.lexer.next();
            if token == Token::End {
                self.scan.unsure = true;
                return;
            }
        }
    }

    /// The code in a group whose opening bracket was just read.
    fn group(&mut self) {
        let mut depth = 1;
        let mut before = Before::Other;
        while depth > 0 && !self.scan.unsure {
            let token = self.lexer.next();
            match token {
                Token::Open(_) => depth += 1,
                Token::Close(_) => depth -= 1,
                Token::End => self.scan.unsure = true,
                _ => {}
            }
            before = self.code(token, before);
        }
    }
}

pub fn scan(text: &str) -> Scan<'_> {
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    // A shebang, unless it is an inner attribute.
    if text[at..].starts_with("#!") && !text[at + 2..].trim_start().starts_with('[') {
        at = memchr(b'\n', text.as_bytes()).unwrap_or(text.len());
    }
    let mut scanner = Scanner {
        lexer: Lexer {
            text,
            bytes: text.as_bytes(),
            at,
            broken: false,
        },
        scan: Scan::default(),
        seen: FxHashSet::default(),
        seen_crate: FxHashSet::default(),
        modules: Vec::new(),
        path: Vec::new(),
        file_test: false,
        test: false,
    };
    scanner.items();
    scanner.scan.unsure |= scanner.lexer.broken;
    scanner.scan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(text: &str) -> Vec<&str> {
        let scan = scan(text);
        assert!(!scan.unsure, "{text}");
        let mut names: Vec<&str> = scan.roots.iter().map(|root| root.name).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn crate_names(text: &str) -> Vec<&str> {
        let scan = scan(text);
        assert!(!scan.unsure, "{text}");
        scan.crate_names.iter().map(|(name, _)| *name).collect()
    }

    fn declared(text: &str) -> Vec<&str> {
        let scan = scan(text);
        assert!(!scan.unsure, "{text}");
        scan.declared.iter().map(|d| d.name).collect()
    }

    #[test]
    fn keywords_are_sorted() {
        // `binary_search` needs it; `is_keyword` holds the list, so ask it for each word.
        for word in "as async await break const continue do dyn else enum extern false fn for if impl in let \
                     loop match mod move mut pub ref return static struct trait true type unsafe use where \
                     while yield"
            .split_whitespace()
        {
            assert!(is_keyword(word), "{word}");
        }
        for word in [
            "raw", "safe", "gen", "try", "union", "default", "self", "crate", "log",
        ] {
            assert!(!is_keyword(word), "{word}");
        }
    }

    #[test]
    fn the_first_segment_of_every_path() {
        for (text, expected) in [
            ("fn f() { a::b(); }", vec!["a"]),
            ("fn f() { a::b::c::<d::E>(); }", vec!["a", "d"]),
            ("fn f() -> ::a::B { x.y::<z::W>() }", vec!["a", "z"]),
            ("fn f(x: &mut a::B, y: dyn b::C) {}", vec!["a", "b"]),
            ("fn f() { <T as a::B>::c(); }", vec!["a"]),
            ("fn f() { for i in 0..a::B {} }", vec!["a"]),
            ("fn f() { for i in x.y..=a::B {} }", vec!["a"]),
            (
                "fn f() { if !(a::b()) {} while !(c::d()) {} return !(e::f()) }",
                vec!["a", "c", "e"],
            ),
            ("fn f() { x != (a::b()) }", vec!["a"]),
            ("fn f() { a /* : */\n  ::b() }", vec!["a"]),
            ("fn f() { r#a::b() }", vec!["a"]),
            (
                "fn f() { raw::b(); safe::c(); gen::d(); union::e(); default::f() }",
                vec!["default", "gen", "raw", "safe", "union"],
            ),
            (
                "default::a! {} safe::b!(); macro_rules::c![];",
                vec!["default", "macro_rules", "safe"],
            ),
            ("a::b! { c::d }", vec!["a"]),
            ("#[a::b(c)] #[derive(d::E)] struct F;", vec!["a", "d"]),
            ("struct F { #[a::b] c: d::E }", vec!["a", "d"]),
            (
                "impl a::B for c::D<{ e::F }> { fn g() { h::i() } }",
                vec!["a", "c", "e", "h"],
            ),
            ("const A: b::C = b::C { d: 1 } + e::F;", vec!["b", "e"]),
            ("const A: B = if C { d::e } else { f::g };", vec!["d", "f"]),
            ("fn f() -> G<{ 1 }> { a::b() }", vec!["a"]),
        ] {
            assert_eq!(roots(text), expected, "{text}");
        }
    }

    #[test]
    fn every_use_tree() {
        for (text, expected) in [
            ("use a;", vec!["a"]),
            ("use a as b;", vec!["a"]),
            ("use ::a::b;", vec!["a"]),
            ("use a::{b::c, d, e::{f, g::*}, self};", vec!["a"]),
            (
                "use {a::b, c, ::d::e, f::{g, h}};",
                vec!["a", "c", "d", "f"],
            ),
            ("fn f() { use a::b; }", vec!["a"]),
            ("extern crate a as b;", vec!["a"]),
            ("fn f() -> impl Sized + use<'a, T> { a::b() }", vec!["a"]),
        ] {
            assert_eq!(roots(text), expected, "{text}");
        }
        assert_eq!(
            crate_names("use crate::{a, b::{c, d}, e::*};"),
            ["a", "b", "e"]
        );
        assert_eq!(
            crate_names("use crate::{self as x}; use crate::*;"),
            [""; 0]
        );
        assert_eq!(crate_names("fn f() { crate::a::b(crate::c) }"), ["a", "c"]);
        assert_eq!(crate_names("pub(crate) fn f() {}"), [""; 0]);
    }

    #[test]
    fn text_is_not_code() {
        for text in [
            "// a::b\nfn f() {}",
            "/* a::b /* c::d */ e::f */ fn f() {}",
            r##"fn f() { "a::b \" c::d"; r#"e::f " g::h"#; b"i::j"; br"k::l"; c"m::n"; }"##,
            r"fn f() { '\''; '\u{1F600}'; 'a'; '\''; b'\\'; b'\''; '\u{e9}' }",
            "fn f<'a>(x: &'a str) -> &'a str { 'b: loop { break 'b } }",
            "fn f() { x!(a::b); y! { c::d } z![e::f]; }",
            "macro_rules! m { ($a:ident) => { a::b!($a); $crate::c }; }",
            "#!/usr/bin/env a::b\nfn f() {}",
            "fn f() { 1.0e10; 0x1f; 1_u8; 1..2; x.0.1; }",
        ] {
            assert_eq!(roots(text), [""; 0], "{text}");
            assert_eq!(crate_names(text), [""; 0], "{text}");
        }
        assert_eq!(roots("fn f() { '\"'; a::b(); '\"' }"), ["a"]);
    }

    #[test]
    fn what_the_top_level_declares() {
        assert_eq!(
            declared(
                "pub mod a; mod b { fn no() {} } pub(crate) struct C<T>(T) where T: X; enum D { No }
                 pub const fn e() { fn no() {} } unsafe extern \"C\" fn f() {} static mut G: u8 = 1;
                 const H: u8 = { const NO: u8 = 1; NO }; union I { no: u8 } type J = u8; trait K {}
                 macro_rules! l { () => { fn no() {} } } use x::{m, n as o, p::{self}}; pub async fn q() {}
                 extern crate r as s; thread_local! { static NO: u8 = 1; } impl No { fn no() {} }"
            ),
            ["a", "b", "C", "D", "e", "f", "G", "H", "I", "J", "K", "l", "m", "o", "p", "q", "s"]
        );
        let scan =
            scan("use a::{self}; use a::b; use crate::c; use crate::d as e; extern crate f;");
        let flags: Vec<(&str, bool, bool)> = scan
            .declared
            .iter()
            .map(|d| (d.name, d.from_itself, d.from_root))
            .collect();
        assert_eq!(
            flags,
            [
                ("a", true, false),
                ("b", false, false),
                ("c", false, true),
                ("e", false, false),
                ("f", true, false)
            ]
        );
    }

    #[test]
    fn globs_of_the_files_own_module() {
        let text = "use a::*; pub use {b::{c::*, d}, self::e::*}; use ::f::*; use crate::g::h::*;
                    mod m { use i::*; } fn f() { use j::*; }";
        assert_eq!(
            scan(text).globs,
            [
                vec!["a"],
                vec!["b", "c"],
                vec!["self", "e"],
                vec!["crate", "g", "h"]
            ]
        );
    }

    #[test]
    fn what_some_builds_leave_out() {
        let text = "#[cfg(test)] mod a; #[cfg(unix)] mod b; #[cfg(all(test, unix))] mod c;
                    #[cfg(any())] mod d { mod e; #[macro_export] macro_rules! x { () => {} } }
                    mod f { #![cfg(unix)] mod g; } mod h;
                    #[cfg(unix)] #[macro_export] macro_rules! y { () => {} }";
        let scan = scan(text);
        let mods: Vec<(&str, bool, bool)> = scan
            .mods
            .iter()
            .map(|module| (module.name, module.test, module.conditional))
            .collect();
        assert_eq!(
            mods,
            [
                ("a", true, false),
                ("b", false, true),
                ("c", true, true),
                ("e", false, true),
                ("g", false, true),
                ("h", false, false)
            ]
        );
        assert_eq!(scan.exported_macros, ["y"]);
        assert!(!scan.conditional);
        assert!(super::scan("#![cfg(unix)] fn f() {}").conditional);
        assert!(!super::scan("#![cfg(test)] fn f() {}").conditional);
    }

    #[test]
    fn modules_and_their_files() {
        let text =
            "mod a; #[path = \"x/y.rs\"] pub mod b; mod c { mod d; mod e { pub mod r#type; } }
                    #[cfg(test)] mod f; fn g() { mod no; } x! { mod no; } mod h;";
        let scan = scan(text);
        assert!(!scan.unsure);
        let mods: Vec<(&str, Option<&str>, bool, Option<&str>)> = scan
            .mods
            .iter()
            .map(|m| {
                (
                    m.name,
                    m.path,
                    m.test,
                    m.inside.map(|i| scan.inlines[i].name),
                )
            })
            .collect();
        assert_eq!(
            mods,
            [
                ("a", None, false, None),
                ("b", Some("x/y.rs"), false, None),
                ("d", None, false, Some("c")),
                ("type", None, false, Some("e")),
                ("f", None, true, None),
                ("h", None, false, None),
            ]
        );
    }

    #[test]
    fn code_for_tests_only() {
        let tests = |text: &str| -> Vec<(String, bool)> {
            scan(text)
                .roots
                .iter()
                .map(|root| (root.name.to_string(), root.test))
                .collect()
        };
        let one = |text: &str| tests(text)[0].1;
        assert!(one("#[cfg(test)] mod t { fn f() { a::b() } }"));
        assert!(one("#[cfg(test)] mod t { mod u { use a::b; } }"));
        assert!(one("#[cfg(all(test, unix))] fn f() { a::b() }"));
        assert!(one("#[test] fn f() { a::b() }"));
        assert!(one("#![cfg(test)]\nfn f() { a::b() }"));
        assert!(one("mod t { #![cfg(test)] fn f() { a::b() } }"));
        for text in [
            "#[cfg(not(test))] fn f() { a::b() }",
            "#[cfg(any(test, unix))] fn f() { a::b() }",
            "#[cfg(tests)] fn f() { a::b() }",
            "#[tokio(test)] fn f() { a::b() }",
            "#[test_case] fn f() { a::b() }",
            "#[cfg(test)] fn g() {} fn f() { a::b() }",
            "#[cfg(test)] mod t {} use a::b;",
            "#[cfg(test)] use c; use a::b;",
        ] {
            assert!(!tests(text).last().unwrap().1, "{text}");
        }
    }

    #[test]
    fn what_it_cannot_follow_is_left_to_syn() {
        for text in [
            "fn f() {",
            "fn f() }",
            "mod a { mod b;",
            "/* a",
            "const A: &str = \"a",
            "const A: &str = r#\"a\";",
            "use a::;",
            "use a::b fn f() {}",
            "#[cfg_attr(unix, path = \"a.rs\")] mod a;",
            "#[path = r\"a.rs\"] mod a;",
            "#![feature(rustc_private)]",
            "#![register_tool(a)]",
        ] {
            assert!(scan(text).unsure, "{text}");
        }
    }

    #[test]
    fn no_input_panics_or_hangs() {
        let source = include_str!("resolve_scan.rs");
        let ends: Vec<usize> = source.char_indices().map(|(at, _)| at).collect();
        for window in ends.windows(300).step_by(7) {
            scan(&source[window[0]..window[299]]);
        }
        assert!(scan(&"use a::{".repeat(100_000)).unsure);
        assert!(scan(&"mod a {".repeat(100_000)).unsure);
        assert!(
            !scan(&format!(
                "fn f() {}{}",
                "{".repeat(100_000),
                "}".repeat(100_000)
            ))
            .unsure
        );
    }
}
